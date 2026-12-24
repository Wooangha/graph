//! The inbox as the app shows it (docs/ask-user-spec.md 4.1–4.5): every machine's questions,
//! errors and replies in one list, the badge, and what the user read (`inbox.json`). Pure: the
//! screen calls these with what it last read from each machine.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::drawing::{fence, figure};

use super::{InboxQuestion, InboxReply, InboxResponse, ReplyKind, display_name, plain_text};

/// What the app last read from one machine.
#[derive(Clone, Copy, Debug)]
pub struct MachineInput<'a> {
    /// The machine's key (what `inbox.json` and the drafts go by).
    pub machine: &'a str,
    /// Its name as the user knows it: `집 서버`.
    pub label: &'a str,
    /// `GET /api/inbox`; `None` for an older backend, which has none (404).
    pub inbox: Option<&'a InboxResponse>,
    /// `GET /api/graphs`: the graphs, their errors, and for an older backend its replies.
    pub graphs: Option<&'a Value>,
    /// Whether the machine answers now. A card of one that doesn't stays, unanswerable.
    pub connected: bool,
}

/// Where an item is: the graph's name, after the machine's when there are several (`집 서버 › 쇼핑몰`).
fn place(label: &str, graph_name: &str, several: bool) -> String {
    let graph = display_name(graph_name);
    if several { format!("{} › {graph}", display_name(label)) } else { graph }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewQuestion {
    pub machine: String,
    pub place: String,
    pub connected: bool,
    pub question: InboxQuestion,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewError {
    pub machine: String,
    pub place: String,
    pub graph: String,
    pub node: u64,
    pub name: String,
    pub text: String,
    /// Tells one failure of the agent from its next: a dismissed one stays away until it fails again.
    pub seq: u64,
    pub failure: Option<crate::runtime::health::FailureKind>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewReply {
    pub machine: String,
    pub place: String,
    pub read: bool,
    pub reply: InboxReply,
    /// Its folded text (`reply_glance`), made once here rather than on every render.
    pub glance: String,
}

/// The inbox's sections in their order (spec 4.2): questions oldest first, the rest newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InboxView {
    /// Blocking questions: the agent waits.
    pub questions: Vec<ViewQuestion>,
    /// Default questions: the agent goes on with the default (`기본값으로 진행 중`).
    pub defaults: Vec<ViewQuestion>,
    pub errors: Vec<ViewError>,
    pub replies: Vec<ViewReply>,
}

/// The badge on the inbox button (spec 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    None,
    /// Only unread replies: a dot, no number.
    Dot,
    /// Blocking questions + errors + long usage-limit blocks; red when there is an error, else
    /// amber.
    Count {
        n: usize,
        red: bool,
    },
}

impl InboxView {
    /// `long_blocks`: the usage-limit items the user hasn't chosen to wait out (limit spec 2.4).
    pub fn badge(&self, long_blocks: usize) -> Badge {
        let n = self.questions.len() + self.errors.len() + long_blocks;
        if n > 0 {
            Badge::Count { n, red: !self.errors.is_empty() }
        } else if self.replies.iter().any(|r| !r.read) {
            Badge::Dot
        } else {
            Badge::None
        }
    }

    /// The tooltip of a narrow top bar's button (spec 4.9): `수신함 · 질문 2 · 오류 1`.
    pub fn tooltip(&self) -> String {
        let mut parts = vec!["수신함".to_string()];
        if !self.questions.is_empty() {
            parts.push(format!("질문 {}", self.questions.len()));
        }
        if !self.errors.is_empty() {
            parts.push(format!("오류 {}", self.errors.len()));
        }
        parts.join(" · ")
    }

    /// Leaves out the errors the user dismissed (`지우기`), by machine, graph, agent and failure:
    /// the agent's next failure shows again. They count for nothing then (4.1).
    pub fn without_dismissed(mut self, dismissed: &HashSet<(String, String, u64, u64)>) -> Self {
        self.errors.retain(|e| !dismissed.contains(&(e.machine.clone(), e.graph.clone(), e.node, e.seq)));
        self
    }

    /// Whether graph `graph` of `machine` gets the unread dot in the list on the left (spec 4.5):
    /// an unread reply or an error. Not a question that was answered.
    pub fn graph_dot(&self, machine: &str, graph: &str) -> bool {
        self.replies.iter().any(|r| !r.read && r.machine == machine && r.reply.graph == graph)
            || self.errors.iter().any(|e| e.machine == machine && e.graph == graph)
    }
}

/// The graph ids and names of a `/api/graphs` answer, in the index's order.
pub fn graphs_of(graphs: &Value) -> Vec<(String, String)> {
    graphs["index"]["graphs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| Some((g["id"].as_str()?.to_string(), g["name"].as_str().unwrap_or_default().to_string())))
        .collect()
}

/// The agents in error of a `/api/graphs` answer, with their graph's name (no place yet).
fn errors_of(graphs: &Value) -> Vec<(String, ViewError)> {
    let names: BTreeMap<String, String> = graphs_of(graphs).into_iter().collect();
    let mut out = Vec::new();
    for (id, status) in graphs["status"].as_object().into_iter().flatten() {
        for e in status["error_nodes"].as_array().into_iter().flatten() {
            let error = ViewError {
                machine: String::new(),
                place: String::new(),
                graph: id.clone(),
                node: e["id"].as_u64().unwrap_or(0),
                name: display_name(e["name"].as_str().unwrap_or_default()),
                text: plain_text(e["text"].as_str().unwrap_or_default()),
                seq: e["seq"].as_u64().unwrap_or(0),
                failure: serde_json::from_value(e["kind"].clone()).ok(),
            };
            out.push((names.get(id).cloned().unwrap_or_default(), error));
        }
    }
    out
}

/// What an older backend (no `/api/inbox`) tells: each graph's newest answer to the user, from
/// `/api/graphs`, with no question. Its id is when it came, which is all it has (spec 3.3, 6).
pub fn older_backend_inbox(graphs: &Value) -> InboxResponse {
    let names: BTreeMap<String, String> = graphs_of(graphs).into_iter().collect();
    let mut replies: Vec<InboxReply> = graphs["status"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, status)| {
            let a = status.get("answered").filter(|a| a.is_object())?;
            let ms = a["ms"].as_i64().unwrap_or(0);
            Some(InboxReply {
                graph: id.clone(),
                graph_name: display_name(names.get(id).map_or("", String::as_str)),
                id: ms.max(0) as u64,
                node: a["node"].as_u64().unwrap_or(0),
                name: display_name(a["name"].as_str().unwrap_or_default()),
                finished_ms: ms,
                kind: ReplyKind::Reply,
                ..Default::default()
            })
        })
        .collect();
    replies.sort_by(|a, b| (b.finished_ms, &b.graph).cmp(&(a.finished_ms, &a.graph)));
    InboxResponse { replies, ..Default::default() }
}

/// Every machine's inbox in one (spec 4.2). `read`: what the user read, after `ReadMarks::observe`.
pub fn build(machines: &[MachineInput<'_>], read: &ReadMarks) -> InboxView {
    let several = machines.len() > 1;
    let mut view = InboxView::default();
    for m in machines {
        let older;
        let inbox = match (m.inbox, m.graphs) {
            (Some(inbox), _) => inbox,
            (None, Some(graphs)) => {
                older = older_backend_inbox(graphs);
                &older
            }
            (None, None) => continue,
        };
        for q in &inbox.questions {
            let item = ViewQuestion {
                machine: m.machine.to_string(),
                place: place(m.label, &q.graph_name, several),
                connected: m.connected,
                question: q.clone(),
            };
            if q.blocking { view.questions.push(item) } else { view.defaults.push(item) }
        }
        for r in &inbox.replies {
            view.replies.push(ViewReply {
                machine: m.machine.to_string(),
                place: place(m.label, &r.graph_name, several),
                read: read.is_read(m.machine, &r.graph, r.id),
                glance: reply_glance(&r.preview, r.truncated),
                reply: r.clone(),
            });
        }
        for (graph_name, e) in m.graphs.map(errors_of).unwrap_or_default() {
            let place = place(m.label, &graph_name, several);
            view.errors.push(ViewError { machine: m.machine.to_string(), place, ..e });
        }
    }
    // Questions: the one waited for longest first. The rest: newest first.
    view.questions.sort_by(|a, b| {
        (a.question.created_ms, &a.machine, &a.question.graph, a.question.id).cmp(&(
            b.question.created_ms,
            &b.machine,
            &b.question.graph,
            b.question.id,
        ))
    });
    view.defaults.sort_by(|a, b| {
        (b.question.created_ms, &b.machine, &b.question.graph, b.question.id).cmp(&(
            a.question.created_ms,
            &a.machine,
            &a.question.graph,
            a.question.id,
        ))
    });
    view.replies.sort_by(|a, b| {
        (b.reply.finished_ms, &b.machine, &b.reply.graph, b.reply.id).cmp(&(
            a.reply.finished_ms,
            &a.machine,
            &a.reply.graph,
            a.reply.id,
        ))
    });
    view
}

/// The order cards are shown in while the user writes or chooses (spec 4.2): the ones shown keep
/// their places, a gone one leaves, a new one goes below.
pub fn keep_order<K: Clone + Eq + std::hash::Hash>(shown: &[K], now: &[K]) -> Vec<K> {
    let present: HashSet<&K> = now.iter().collect();
    let mut out: Vec<K> = shown.iter().filter(|k| present.contains(k)).cloned().collect();
    let kept: HashSet<K> = out.iter().cloned().collect();
    out.extend(now.iter().filter(|k| !kept.contains(k)).cloned());
    out
}

/// A folded reply's text (spec 4.5 "접힌 답장"): the preview as one paragraph to read, without
/// the marks of its markdown. `truncated`: the backend cut the reply at `PREVIEW_CHARS`, so its
/// last word is likely cut too; it goes, and `…` says there is more. The marks the cut left
/// unclosed on its last line go too. The row clamps it to two lines by its real width.
pub fn reply_glance(preview: &str, truncated: bool) -> String {
    let mut pieces: Vec<Piece> = Vec::new();
    // As the reply was written: the opened one finds its code blocks in this, tabs and all.
    let lines: Vec<&str> = preview.lines().collect();
    // The line the cut is in: the last one with something on it. Marks pair within a line here,
    // so the cut can leave one unclosed only there.
    let cut_line = if truncated { lines.iter().rposition(|l| !plain_text(l).trim().is_empty()) } else { None };
    let mut k = 0;
    while k < lines.len() {
        let Some(code) = fence::block(&lines, k, false) else {
            pieces.extend(line_piece(&plain_text(lines[k]), cut_line == Some(k)));
            k += 1;
            continue;
        };
        if let Some(drawing) = figure::summary(&code) {
            // Not through `line_piece`: a chart's title is no markdown.
            pieces.push(Piece { text: plain_text(&drawing), list: false, code: true });
        } else {
            // `(코드 N줄)`, after the marker of the item it opened in.
            let line = format!("{}(코드 {}줄)", code.item.unwrap_or_default(), code.code.len());
            pieces.extend(line_piece(&plain_text(&line), false).map(|piece| Piece { code: true, ..piece }));
        }
        k = code.next;
    }
    let mut out = String::new();
    // The last piece stands for a code block: no word of it is cut.
    let mut ends_in_code = false;
    for piece in pieces {
        let text = piece.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            let sentence = out.ends_with(['.', '?', '!', '…', ':', '。', ')']);
            out.push_str(if sentence && !piece.list { " " } else { " · " });
        }
        out.push_str(&text);
        ends_in_code = piece.code;
    }
    if out.is_empty() {
        return "빈 답장이에요".into();
    }
    if truncated {
        if !ends_in_code {
            let chars: Vec<char> = out.chars().collect();
            let from = chars.len().saturating_sub(GLANCE_WORD);
            if let Some(space) = chars[from..].iter().rposition(|c| *c == ' ') {
                out = chars[..from + space].iter().collect();
            }
        }
        let kept = out.trim_end_matches([' ', '·', ',']).len();
        out.truncate(kept);
        out.push('…');
    }
    out
}

/// One line of an agent's words in a list, without the marks of its markdown; `None` when nothing
/// is left of it. Not for a line that opens a code block.
pub fn line_glance(line: &str) -> Option<String> {
    let text = line_piece(&plain_text(line), false)?.text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// How far from the end a truncated glance looks for the space before its cut word (spec 4.5,
/// [추정]): a longer word stays whole.
const GLANCE_WORD: usize = 20;

/// One line of a reply in its glance, or one code block. `list`: an item of a list, always joined
/// with ` · `.
struct Piece {
    text: String,
    list: bool,
    code: bool,
}

/// A line as the glance has it (spec 4.5 step 2); `None` for a line that is left out. `cut`: the
/// preview was cut at its end, so a mark it leaves open goes (spec 4.5 step 5).
fn line_piece(line: &str, cut: bool) -> Option<Piece> {
    let mut t = line.trim();
    // As many as there are, without calling itself: a line can be full of them.
    while let Some(rest) = t.strip_prefix('>') {
        t = rest.trim_start();
    }
    if t.is_empty() || is_rule(t) {
        return None;
    }
    if t.starts_with('|') {
        if t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) && t.contains('-') {
            return None;
        }
        let cells = table_cells(t);
        let last = cells.len() - 1;
        let cells: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(k, c)| inline(c.trim(), cut && k == last))
            .filter(|c| !c.trim().is_empty())
            .collect();
        return Some(Piece { text: cells.join(" · "), list: false, code: false });
    }
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && (t.len() == hashes || t[hashes..].starts_with(' ')) {
        let mut rest = t[hashes..].trim();
        let open = rest.trim_end_matches('#');
        if open.is_empty() || open.ends_with(' ') {
            rest = open.trim_end();
        }
        return Some(Piece { text: inline(rest, cut), list: false, code: false });
    }
    if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ ")) {
        let rest = rest.trim_start();
        let rest = ["[ ] ", "[x] ", "[X] "].iter().find_map(|task| rest.strip_prefix(task)).unwrap_or(rest);
        return Some(Piece { text: inline(rest, cut), list: true, code: false });
    }
    Some(Piece { text: inline(t, cut), list: false, code: false })
}

/// `---`, `***`, `___` (three or more of one, spaces between allowed).
fn is_rule(t: &str) -> bool {
    let mut marks = t.chars().filter(|c| *c != ' ');
    let Some(mark) = marks.next().filter(|c| matches!(c, '-' | '*' | '_')) else { return false };
    let mut count = 1;
    for c in marks {
        if c != mark {
            return false;
        }
        count += 1;
    }
    count >= 3
}

/// A table row's cells; an escaped `\|` stays in its cell.
fn table_cells(row: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut chars = row.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cells.last_mut().unwrap().push('\\');
                cells.last_mut().unwrap().push(chars.next().unwrap());
            }
            '|' => cells.push(String::new()),
            c => cells.last_mut().unwrap().push(c),
        }
    }
    cells
}

/// A character of a line on its way to the glance. `literal`: it came from code, an address or
/// an escape, so it is never a mark of emphasis.
#[derive(Clone, Copy)]
struct Tok {
    c: char,
    literal: bool,
}

/// A line without its inline marks (spec 4.5 step 3). `cut`: it ends where the preview was cut;
/// the `**`, `~~`, backtick and `[` the cut leaves open go too (step 5).
fn inline(text: &str, cut: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    emphasis(&scan(&chars, cut), cut)
}

fn starts_with_at(chars: &[char], at: usize, word: &str) -> bool {
    word.chars().enumerate().all(|(k, w)| chars.get(at + k) == Some(&w))
}

/// Escapes, code, links, pictures and addresses: what is left of them, marked literal where it
/// must keep its `*` and `_`. `cut`: `chars` end at the preview's cut, so a backtick that doesn't
/// close goes, a `[` that doesn't close goes, and a link cut in its address keeps only its text.
fn scan(chars: &[char], cut: bool) -> Vec<Tok> {
    let literal = |s: &str| s.chars().map(|c| Tok { c, literal: true }).collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut i = 0;
    // Without one there is no link, and no need to look for its end from every `[`.
    let links = chars.windows(2).any(|pair| pair == [']', '(']);
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && chars.get(i + 1).is_some_and(|n| n.is_ascii_punctuation()) {
            out.push(Tok { c: chars[i + 1], literal: true });
            i += 2;
            continue;
        }
        if c == '`' {
            let run = chars[i..].iter().take_while(|c| **c == '`').count();
            let mut j = i + run;
            let close = loop {
                if j >= chars.len() {
                    break None;
                }
                if chars[j] == '`' {
                    let other = chars[j..].iter().take_while(|c| **c == '`').count();
                    if other == run {
                        break Some(j);
                    }
                    j += other;
                } else {
                    j += 1;
                }
            };
            match close {
                Some(j) => {
                    let mut code: String = chars[i + run..j].iter().collect();
                    if code.len() > 2 && code.starts_with(' ') && code.ends_with(' ') && !code.trim().is_empty() {
                        code = code[1..code.len() - 1].to_string();
                    }
                    out.extend(literal(&code));
                    i = j + run;
                }
                None => {
                    if !cut {
                        out.extend(literal(&"`".repeat(run)));
                    }
                    i += run;
                }
            }
            continue;
        }
        if links
            && c == '!'
            && chars.get(i + 1) == Some(&'[')
            && let Some((_, end)) = link_at(chars, i + 1)
        {
            out.extend(literal("(그림)"));
            i = end + 1;
            continue;
        }
        if links
            && c == '['
            && let Some((text_end, end)) = link_at(chars, i)
        {
            out.extend(scan(&chars[i + 1..text_end], false));
            i = end + 1;
            continue;
        }
        if cut && (c == '[' || (c == '!' && chars.get(i + 1) == Some(&'['))) {
            let open = if c == '!' { i + 1 } else { i };
            match bracket_end(chars, open) {
                // Its `]` is past the cut.
                None if c == '[' => {
                    i += 1;
                    continue;
                }
                // Its address is cut: the rest of the line is that address.
                Some(text_end) if chars.get(text_end + 1) == Some(&'(') => {
                    if c == '!' {
                        out.extend(literal("(그림)"));
                    } else {
                        out.extend(scan(&chars[open + 1..text_end], false));
                    }
                    break;
                }
                _ => {}
            }
        }
        if c == '<'
            && ["https://", "http://", "mailto:"].iter().any(|s| starts_with_at(chars, i + 1, s))
            && let Some(close) = chars[i + 1..].iter().position(|c| *c == '>' || c.is_whitespace() || *c == '<')
            && chars[i + 1 + close] == '>'
        {
            out.extend(chars[i + 1..i + 1 + close].iter().map(|&c| Tok { c, literal: true }));
            i += close + 2;
            continue;
        }
        if (i == 0 || !chars[i - 1].is_alphanumeric())
            && ["https://", "http://"].iter().any(|s| starts_with_at(chars, i, s))
        {
            while i < chars.len() && !chars[i].is_whitespace() {
                out.push(Tok { c: chars[i], literal: true });
                i += 1;
            }
            continue;
        }
        out.push(Tok { c, literal: false });
        i += 1;
    }
    out
}

/// `[text](address)` at `open` (its `[`): where the text ends (its `]`) and where the link does
/// (its `)`).
fn link_at(chars: &[char], open: usize) -> Option<(usize, usize)> {
    let text_end = bracket_end(chars, open)?;
    if chars.get(text_end + 1) != Some(&'(') {
        return None;
    }
    let mut depth = 0;
    let mut i = text_end + 1;
    loop {
        match chars.get(i)? {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((text_end, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// The `]` that closes the `[` at `open`.
fn bracket_end(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = open;
    loop {
        match chars.get(i)? {
            '\\' => i += 1,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// `**`, `__`, `*`, `_` and `~~` that pair up go; their text stays. `_`, `__` and a single `*`
/// pair only on a word's edges, so `file_name_here` and `2*3*4` keep theirs; `**` and `~~` may
/// touch a word (`**결론**은`). A mark that pairs with none stays, but with `cut` (the line ends at
/// the preview's cut) a `**` or `~~` that opens and finds no closer goes, with the rest of its run
/// (`***`): its closer was cut off.
fn emphasis(toks: &[Tok], cut: bool) -> String {
    let n = toks.len();
    let mut gone = vec![false; n];
    let mark = |k: usize| (!toks[k].literal && matches!(toks[k].c, '*' | '_' | '~')).then_some(toks[k].c);
    let before = |gone: &[bool], k: usize| (0..k).rev().find(|j| !gone[*j]).map(|j| toks[j].c);
    let after = |gone: &[bool], k: usize| (k..n).find(|j| !gone[*j]).map(|j| toks[j].c);
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let mut i = 0;
    while i < n {
        let Some(c) = mark(i).filter(|_| !gone[i]) else {
            i += 1;
            continue;
        };
        let double = i + 1 < n && !gone[i + 1] && mark(i + 1) == Some(c);
        let len = if double { 2 } else { 1 };
        // Whether this mark has to sit on a word's edge.
        let edge = c == '_' || !double;
        if c == '~' && !double {
            i += 1;
            continue;
        }
        let opens = !space(after(&gone, i + len)) && !(edge && word(before(&gone, i)));
        let run = |k: usize| k < n && !gone[k] && mark(k) == Some(c);
        let closes = |k: usize| {
            let fits = if double { run(k) && run(k + 1) } else { run(k) && !run(k + 1) && !run(k - 1) };
            fits && !space(before(&gone, k)) && !(edge && word(after(&gone, k + len)))
        };
        let closer = if opens { (i + len + 1..n).find(|&k| closes(k)) } else { None };
        if let Some(k) = closer {
            for j in (i..i + len).chain(k..k + len) {
                gone[j] = true;
            }
        } else if cut && double && c != '_' && !after(&gone, i + len).is_some_and(char::is_whitespace) {
            let mut j = i;
            while j < n && !gone[j] && mark(j) == Some(c) {
                gone[j] = true;
                j += 1;
            }
            i = j;
            continue;
        }
        i += len;
    }
    toks.iter().zip(&gone).filter(|(_, g)| !**g).map(|(t, _)| t.c).collect()
}

/// The graph ids `ReadMarks::observe` may take in now. `inbox_current`: the inbox in hand was
/// read for the `inbox_rev` the graph list has. A graph list newer than its inbox can name a graph
/// whose replies that inbox doesn't have yet: such a graph would be taken as first seen with no
/// replies, and the replies it had would then come as unread. It waits for the inbox; the graphs
/// seen already go on (one that is gone still leaves).
pub fn graphs_to_observe(read: &ReadMarks, machine: &str, graphs: &[String], inbox_current: bool) -> Vec<String> {
    graphs.iter().filter(|g| inbox_current || read.has_graph(machine, g)).cloned().collect()
}

/// What the user read, on this PC only: `inbox.json` next to `notify.json` (spec 4.5). Per machine
/// and graph, the reply ids read. A graph that is here was seen: a reply that comes to it later,
/// even while the app is off, is unread. A graph seen for the first time has its replies read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadMarks {
    pub machines: BTreeMap<String, BTreeMap<String, BTreeSet<u64>>>,
    /// The machines whose marks are an older backend's (its reply ids are when they came, not
    /// request numbers): when that changes, the machine's marks start over as first seen.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub older: BTreeSet<String>,
}

impl ReadMarks {
    pub fn path(root: &Path) -> PathBuf {
        root.join("inbox.json")
    }

    /// The marks saved in `root`; none when the file is missing or unreadable.
    pub fn load(root: &Path) -> Self {
        std::fs::read(Self::path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(root)?;
        std::fs::write(Self::path(root), serde_json::to_vec_pretty(self).unwrap_or_default())
    }

    pub fn is_read(&self, machine: &str, graph: &str, id: u64) -> bool {
        self.machines.get(machine).and_then(|g| g.get(graph)).is_some_and(|ids| ids.contains(&id))
    }

    /// Takes in what `machine` has now: `graphs`, every graph id it has (its index), and its
    /// replies; `older`: they come from an older backend (no `/api/inbox`). A graph seen for the
    /// first time has all its replies read; ids no longer listed leave; a graph that is gone
    /// leaves. A machine whose backend went from older to newer (or back) starts over: the ids
    /// it had are of another kind, so everything it lists now counts as first seen. Returns
    /// whether anything changed (to save).
    pub fn observe(&mut self, machine: &str, graphs: &[String], replies: &[InboxReply], older: bool) -> bool {
        let before = (self.machines.get(machine).cloned(), self.older.contains(machine));
        if before.1 != older {
            self.machines.remove(machine);
        }
        if older {
            self.older.insert(machine.to_string());
        } else {
            self.older.remove(machine);
        }
        let marks = self.machines.entry(machine.to_string()).or_default();
        let mut listed: BTreeMap<&str, BTreeSet<u64>> = graphs.iter().map(|g| (g.as_str(), BTreeSet::new())).collect();
        for r in replies {
            listed.entry(r.graph.as_str()).or_default().insert(r.id);
        }
        marks.retain(|g, _| listed.contains_key(g.as_str()));
        for (graph, ids) in listed {
            match marks.get_mut(graph) {
                Some(read) => read.retain(|id| ids.contains(id)),
                None => {
                    marks.insert(graph.to_string(), ids);
                }
            }
        }
        before != (self.machines.get(machine).cloned(), self.older.contains(machine))
    }

    /// Whether graph `graph` of `machine` was seen already.
    pub fn has_graph(&self, machine: &str, graph: &str) -> bool {
        self.machines.get(machine).is_some_and(|g| g.contains_key(graph))
    }

    /// Opened, or its agent's activity opened (spec 4.5).
    pub fn mark_read(&mut self, machine: &str, graph: &str, id: u64) -> bool {
        self.machines.entry(machine.to_string()).or_default().entry(graph.to_string()).or_default().insert(id)
    }

    /// `모두 읽음`: every reply in `view`.
    pub fn mark_all_read(&mut self, view: &InboxView) -> bool {
        let mut changed = false;
        for r in view.replies.iter().filter(|r| !r.read) {
            changed |= self.mark_read(&r.machine, &r.reply.graph, r.reply.id);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Ask;
    use serde_json::json;

    fn question(graph: &str, id: u64, ms: i64, blocking: bool) -> InboxQuestion {
        InboxQuestion {
            graph: graph.into(),
            graph_name: format!("{graph}-name"),
            id,
            node: 1,
            name: "dev".into(),
            created_ms: ms,
            ask: Ask { to_user: true, question: format!("q{id}?"), ..Default::default() },
            blocking,
            ..Default::default()
        }
    }

    fn reply(graph: &str, id: u64, ms: i64) -> InboxReply {
        InboxReply {
            graph: graph.into(),
            graph_name: format!("{graph}-name"),
            id,
            node: 2,
            name: "head".into(),
            finished_ms: ms,
            preview: format!("reply {id}"),
            ..Default::default()
        }
    }

    fn graphs_json(ids: &[&str], errors: &[(&str, u64, &str)]) -> Value {
        let mut status = serde_json::Map::new();
        for id in ids {
            let errs: Vec<Value> = errors
                .iter()
                .filter(|(g, ..)| g == id)
                .map(|(_, node, text)| json!({ "id": node, "name": "qa", "seq": 3, "kind": null, "text": text }))
                .collect();
            status.insert(id.to_string(), json!({ "error_nodes": errs, "answered": null }));
        }
        let index: Vec<Value> = ids.iter().map(|id| json!({ "id": id, "name": format!("{id}-name") })).collect();
        json!({ "index": { "graphs": index }, "status": status, "inbox_rev": 1, "started_ms": 1 })
    }

    fn machine<'a>(name: &'a str, inbox: Option<&'a InboxResponse>, graphs: Option<&'a Value>) -> MachineInput<'a> {
        MachineInput { machine: name, label: name, inbox, graphs, connected: true }
    }

    fn ids(graphs: &Value) -> Vec<String> {
        graphs_of(graphs).into_iter().map(|(id, _)| id).collect()
    }

    /// Stage 2 test 2: the badge counts what the user must act on, in its color; replies alone
    /// are a dot.
    #[test]
    fn the_badge_counts_questions_errors_and_long_blocks_and_a_reply_is_a_dot() {
        let graphs = graphs_json(&["g1"], &[]);
        let mut inbox = InboxResponse { replies: vec![reply("g1", 10, 100)], ..Default::default() };
        let mut read = ReadMarks::default();
        // First seen: its reply is read. Nothing to show.
        assert!(read.observe("local", &ids(&graphs), &inbox.replies, false));
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!(view.badge(0), Badge::None);
        assert_eq!(view.tooltip(), "수신함");
        // A new reply: a dot.
        inbox.replies.insert(0, reply("g1", 11, 200));
        read.observe("local", &ids(&graphs), &inbox.replies, false);
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!(view.badge(0), Badge::Dot);
        // A default question isn't counted; a blocking one and a long block are, in amber.
        inbox.questions = vec![question("g1", 20, 300, true), question("g1", 21, 310, false)];
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!((view.questions.len(), view.defaults.len()), (1, 1));
        assert_eq!(view.badge(1), Badge::Count { n: 2, red: false });
        // An error makes it red.
        let graphs = graphs_json(&["g1"], &[("g1", 3, "로그인이 필요해요")]);
        let view = build(&[machine("local", Some(&inbox), Some(&graphs))], &read);
        assert_eq!(view.badge(1), Badge::Count { n: 3, red: true });
        assert_eq!(view.tooltip(), "수신함 · 질문 1 · 오류 1");
        assert_eq!(view.errors[0].text, "로그인이 필요해요");
        assert_eq!(view.errors[0].seq, 3);
        // Dismissed: out of the list and the count, until the agent fails again.
        let gone = HashSet::from([("local".to_string(), "g1".to_string(), 3, 3)]);
        assert_eq!(view.clone().without_dismissed(&gone).badge(1), Badge::Count { n: 2, red: false });
        let again = HashSet::from([("local".to_string(), "g1".to_string(), 3, 2)]);
        assert_eq!(view.clone().without_dismissed(&again).badge(1), Badge::Count { n: 3, red: true });
        // Read: back to the count without the dot's reason.
        assert!(read.mark_all_read(&view));
        let fine = graphs_json(&["g1"], &[]);
        let view = build(&[machine("local", Some(&inbox), Some(&fine))], &read);
        assert_eq!(view.badge(0), Badge::Count { n: 1, red: false });
        inbox.questions.clear();
        let view = build(&[machine("local", Some(&inbox), Some(&fine))], &read);
        assert_eq!(view.badge(0), Badge::None);
    }

    /// Stage 2 test 2: questions oldest first, the rest newest first, across machines, whose
    /// names go before the graph's when there are several; while the user writes nothing moves
    /// and a new card goes below.
    #[test]
    fn several_machines_come_together_in_order() {
        let home = InboxResponse {
            questions: vec![question("a", 5, 500, true), question("a", 6, 50, false)],
            replies: vec![reply("a", 7, 700)],
            ..Default::default()
        };
        let work = InboxResponse {
            questions: vec![question("b", 1, 100, true), question("b", 2, 900, false)],
            replies: vec![reply("b", 3, 300), reply("b", 4, 800)],
            ..Default::default()
        };
        let (gh, gw) = (graphs_json(&["a"], &[]), graphs_json(&["b"], &[("b", 9, "멈춤")]));
        let machines = [
            MachineInput {
                machine: "home", label: "집 서버", inbox: Some(&home), graphs: Some(&gh), connected: true
            },
            MachineInput { machine: "work", label: "회사", inbox: Some(&work), graphs: Some(&gw), connected: false },
        ];
        let view = build(&machines, &ReadMarks::default());
        let q: Vec<(&str, u64)> = view.questions.iter().map(|q| (q.machine.as_str(), q.question.id)).collect();
        assert_eq!(q, vec![("work", 1), ("home", 5)]);
        assert_eq!(view.questions[0].place, "회사 › b-name");
        assert!(!view.questions[0].connected && view.questions[1].connected);
        let d: Vec<u64> = view.defaults.iter().map(|q| q.question.id).collect();
        assert_eq!(d, vec![2, 6]);
        let r: Vec<u64> = view.replies.iter().map(|r| r.reply.id).collect();
        assert_eq!(r, vec![4, 7, 3]);
        assert_eq!(view.errors[0].place, "회사 › b-name");
        // One machine: the graph's name alone.
        let view = build(&machines[..1], &ReadMarks::default());
        assert_eq!(view.questions[0].place, "a-name");

        // While writing: what is shown stays put, a gone one leaves, a new one goes below.
        assert_eq!(keep_order(&[3, 1, 2], &[1, 2, 3]), vec![3, 1, 2]);
        assert_eq!(keep_order(&[3, 1, 2], &[0, 1, 3, 4]), vec![3, 1, 0, 4]);
        assert_eq!(keep_order::<u64>(&[], &[2, 1]), vec![2, 1]);
    }

    /// Stage 2 test 2: read marks are saved on this PC; a graph seen for the first time has its
    /// replies read; a reply that came while the app was off is unread; ids and graphs that are
    /// gone leave the file; the dot of a graph is an unread reply or an error, not an answer.
    #[test]
    fn read_marks_survive_a_restart_and_a_new_graph_starts_read() {
        let dir = std::env::temp_dir().join(format!("wovi-inbox-read-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let graphs = graphs_json(&["g1", "g2"], &[]);
        let mut replies = vec![reply("g1", 1, 10), reply("g1", 2, 20)];
        let mut read = ReadMarks::load(&dir);
        assert_eq!(read, ReadMarks::default());
        // First look: everything there is read; g2 has nothing yet but is seen.
        assert!(read.observe("m", &ids(&graphs), &replies, false));
        assert!(read.is_read("m", "g1", 1) && read.is_read("m", "g1", 2));
        assert!(read.machines["m"].contains_key("g2"));
        assert!(!read.observe("m", &ids(&graphs), &replies, false), "nothing new: nothing to save");
        read.save(&dir).unwrap();

        // The app is off; replies come to both graphs; the oldest leaves the list.
        replies = vec![reply("g1", 2, 20), reply("g1", 3, 30), reply("g2", 4, 40)];
        let mut read = ReadMarks::load(&dir);
        assert!(read.observe("m", &ids(&graphs), &replies, false));
        assert!(!read.is_read("m", "g1", 3) && !read.is_read("m", "g2", 4), "came while the app was off");
        assert!(read.is_read("m", "g1", 2));
        assert!(!read.machines["m"]["g1"].contains(&1), "gone from the list, gone from the file");
        let inbox = InboxResponse { replies: replies.clone(), ..Default::default() };
        let input =
            MachineInput { machine: "m", label: "m", inbox: Some(&inbox), graphs: Some(&graphs), connected: true };
        let view = build(&[input], &read);
        assert!(view.graph_dot("m", "g1") && view.graph_dot("m", "g2"));
        assert!(read.mark_read("m", "g2", 4));
        let view = build(&[input], &read);
        assert!(!view.graph_dot("m", "g2"));

        // A graph created meanwhile, already with a reply: read. A deleted graph leaves.
        let graphs = graphs_json(&["g1", "g3"], &[]);
        replies.push(reply("g3", 1, 50));
        read.observe(
            "m",
            &ids(&graphs),
            &replies.iter().filter(|r| r.graph != "g2").cloned().collect::<Vec<_>>(),
            false,
        );
        assert!(read.is_read("m", "g3", 1));
        assert!(!read.machines["m"].contains_key("g2"));
        // A graph with an error has the dot; one whose question was answered doesn't.
        let graphs = graphs_json(&["g1", "g3"], &[("g3", 2, "오류")]);
        let inbox = InboxResponse { replies: vec![reply("g3", 1, 50)], ..Default::default() };
        let input =
            MachineInput { machine: "m", label: "m", inbox: Some(&inbox), graphs: Some(&graphs), connected: true };
        let view = build(&[input], &read);
        assert!(view.graph_dot("m", "g3"));
        assert!(!view.graph_dot("m", "g1"));

        // Another machine has marks of its own.
        assert!(!read.is_read("other", "g1", 2));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Stage 2 test 2: an older backend has no `/api/inbox`; the inbox shows its errors and each
    /// graph's newest reply from `/api/graphs`, and no question.
    #[test]
    fn an_older_backend_shows_its_errors_and_newest_replies() {
        let mut graphs = graphs_json(&["g1", "g2"], &[("g2", 4, "실행 실패")]);
        graphs["status"]["g1"]["answered"] = json!({ "node": 2, "name": "head\u{202E}", "ms": 1_000 });
        let mut read = ReadMarks::default();
        let older = older_backend_inbox(&graphs);
        assert_eq!(older.replies.len(), 1);
        assert_eq!((older.replies[0].id, older.replies[0].name.as_str()), (1_000, "head"));
        read.observe("old", &ids(&graphs), &older.replies, true);
        let view = build(&[machine("old", None, Some(&graphs))], &read);
        assert!(view.questions.is_empty() && view.defaults.is_empty());
        assert_eq!(view.errors.len(), 1);
        assert_eq!(view.replies.len(), 1);
        assert!(view.replies[0].read, "first seen");
        // A newer answer is unread.
        graphs["status"]["g1"]["answered"]["ms"] = json!(2_000);
        let older = older_backend_inbox(&graphs);
        read.observe("old", &ids(&graphs), &older.replies, true);
        let view = build(&[machine("old", None, Some(&graphs))], &read);
        assert!(!view.replies[0].read);
        assert_eq!(view.badge(0), Badge::Count { n: 1, red: true });
    }

    /// Review item 7: a machine whose backend was updated (reply ids were when they came, now
    /// request numbers) starts over: its past replies are read, not all new at once.
    #[test]
    fn a_backend_that_gets_the_inbox_starts_its_marks_over() {
        let mut graphs = graphs_json(&["g1"], &[]);
        graphs["status"]["g1"]["answered"] = json!({ "node": 2, "name": "head", "ms": 1_700_000_000_000_i64 });
        let mut read = ReadMarks::default();
        let older = older_backend_inbox(&graphs);
        assert!(read.observe("m", &ids(&graphs), &older.replies, true));
        assert!(read.older.contains("m"));
        let back: ReadMarks = serde_json::from_slice(&serde_json::to_vec(&read).unwrap()).unwrap();
        assert_eq!(back, read, "the flag survives a restart");
        // Updated: the inbox lists request numbers, among them replies the old one never told.
        let replies = vec![reply("g1", 7, 10), reply("g1", 8, 20), reply("g1", 9, 30)];
        assert!(read.observe("m", &ids(&graphs), &replies, false));
        assert!(!read.older.contains("m"));
        assert!(replies.iter().all(|r| read.is_read("m", "g1", r.id)), "first seen again: read");
        assert!(!read.is_read("m", "g1", 1_700_000_000_000), "the old ids went");
        // From then on, as usual: a new reply is unread.
        let more = [replies.clone(), vec![reply("g1", 10, 40)]].concat();
        assert!(!read.observe("m", &ids(&graphs), &more, false), "the marks stay as they were");
        assert!(!read.is_read("m", "g1", 10));
        // Another machine isn't touched.
        read.mark_read("other", "g1", 3);
        assert!(read.observe("m", &ids(&graphs), &older.replies, true), "back to an older one: over again");
        assert!(read.is_read("m", "g1", older.replies[0].id) && read.is_read("other", "g1", 3));
    }

    /// Review: a graph list that came before its inbox doesn't make a new graph first seen
    /// without its replies.
    #[test]
    fn a_new_graph_waits_for_the_inbox_that_has_it() {
        let mut read = ReadMarks::default();
        let one = vec!["g1".to_string()];
        read.observe("m", &one, &[reply("g1", 1, 10)], false);
        // The list names g2 already; the inbox in hand is older and has none of g2's replies.
        let two = vec!["g1".to_string(), "g2".to_string()];
        let now = graphs_to_observe(&read, "m", &two, false);
        assert_eq!(now, one, "g2 waits");
        read.observe("m", &now, &[reply("g1", 1, 10)], false);
        assert!(!read.has_graph("m", "g2"));
        // The inbox caught up: g2 is first seen with its replies, which are read.
        let now = graphs_to_observe(&read, "m", &two, true);
        read.observe("m", &now, &[reply("g1", 1, 10), reply("g2", 5, 20)], false);
        assert!(read.is_read("m", "g2", 5));
        // A graph that is gone still leaves while the inbox lags.
        let now = graphs_to_observe(&read, "m", &["g2".to_string()], false);
        read.observe("m", &now, &[], false);
        assert!(!read.has_graph("m", "g1"));
    }

    /// Stage 2 addition test 1 (spec 4.5 "접힌 답장", step 2): each kind of line.
    #[test]
    fn a_glance_takes_each_kind_of_line_as_the_table_says() {
        for (preview, glance) in [
            // Headings: the text without its marks.
            ("# 하나", "하나"),
            ("###### 여섯", "여섯"),
            ("## 닫는 표시 ##", "닫는 표시"),
            ("## C#", "C#"),
            ("#태그", "#태그"),
            ("####### 일곱", "####### 일곱"),
            // Lists and tasks: always after ` · `, never first.
            ("- 하나", "하나"),
            ("끝났어요.\n- 하나\n* 둘\n+ 셋", "끝났어요. · 하나 · 둘 · 셋"),
            ("할 일:\n- [ ] 남은 것\n- [x] 한 것\n- [X] 또 한 것", "할 일: · 남은 것 · 한 것 · 또 한 것"),
            ("  - 안쪽 목록", "안쪽 목록"),
            // Numbered lists stay as they are.
            ("순서:\n1. 빌드\n2. 올리기", "순서: 1. 빌드 · 2. 올리기"),
            // Quotes: the text without its marks.
            ("> 인용한 말", "인용한 말"),
            ("> > 겹친 인용", "겹친 인용"),
            (">\n> 빈 인용 줄 뒤", "빈 인용 줄 뒤"),
            // Rules and a table's separator row go.
            ("위\n---\n***\n___\n- - -\n아래", "위 · 아래"),
            ("| 이름 | 값 |\n|---|:---:|\n| a | 1 |", "이름 · 값 · a · 1"),
            ("| 빈 칸 | | 뒤 |", "빈 칸 · 뒤"),
            ("| a \\| b | c |", "a | b · c"),
            // A code block, closed or not, is one `(코드 N줄)`.
            ("예:\n```rust\nlet a = 1;\nlet b = 2;\n```\n끝", "예: (코드 2줄) 끝"),
            ("~~~\n한 줄\n~~~\n뒤", "(코드 1줄) 뒤"),
            ("````\n```\n안\n```\n````", "(코드 3줄)"),
            ("코드:\n```sh\ncargo test\n- 목록 아님\n# 제목 아님", "코드: (코드 3줄)"),
            ("```\n```", "(코드 0줄)"),
        ] {
            assert_eq!(reply_glance(preview, false), glance, "{preview:?}");
        }
    }

    /// docs/drawing-spec.md 1: what is a code block here is one in the opened reply too, and one on
    /// an item's line stands as that item's text.
    #[test]
    fn a_glance_finds_the_code_blocks_the_opened_reply_has() {
        for (preview, glance) in [
            ("예:\n    ```\n    a\n    ```\n끝", "예: (코드 1줄) 끝"),
            ("끝났어요.\n- ```rust\n  a\n  b\n  ```\n- 다음", "끝났어요. · (코드 2줄) · 다음"),
            ("할 일:\n- [ ] ```\n  a\n  ```", "할 일: · (코드 1줄)"),
            // A numbered item keeps its number, and joins as one does.
            ("순서:\n1. ```\n   a\n   ```\n2) ~~~\n~~~", "순서: 1. (코드 1줄) 2) (코드 0줄)"),
            ("- ```\na", "(코드 1줄)"),
            // Only like a block's opening line.
            ("```a``` 뒤\n다음", "a 뒤 · 다음"),
            ("- ```a```\n- 둘", "a · 둘"),
            // 13 columns, with spaces and with tabs, which are gone from the text itself.
            ("             ```\n끝", "``` · 끝"),
            ("\t\t\t ```\n끝", "``` · 끝"),
        ] {
            assert_eq!(reply_glance(preview, false), glance, "{preview:?}");
        }
        assert_eq!(reply_glance("예:\n- ```\n  let a = 1;\n  let b", true), "예: · (코드 2줄)…");
    }

    /// docs/drawing-spec.md 1.4: a chart is its title, as written, and a flowchart its name.
    #[test]
    fn a_glance_has_a_drawings_name_in_its_place() {
        let chart = |title: &str| {
            format!(
                "```chart\n{{\"type\":\"bar\",\"title\":\"{title}\",\n\"x\":[\"a\"],\"series\":[{{\"name\":\"s\",\"values\":[1]}}]}}\n```"
            )
        };
        for (preview, glance) in [
            (format!("결과예요.\n{}\n끝", chart("응답 시간 비교")), "결과예요. (차트: 응답 시간 비교) 끝"),
            (format!("앞\n\n{}", chart("하나")), "앞 · (차트: 하나)"),
            // No marks: its title is not markdown.
            (chart("**굵게** `a` [b](c) ~~d~~ \\\\* | e"), "(차트: **굵게** `a` [b](c) ~~d~~ \\* | e)"),
            (chart("# 하나"), "(차트: # 하나)"),
            (chart("둘   \u{200D}\u{202E}셋"), "(차트: 둘 셋)"),
            // Not drawn when opened.
            (chart("제목").replace("bar", "pie"), "(차트)"),
            (format!("- {}", chart("제목")), "(코드 2줄)"),
            ("흐름:\n```mermaid\nflowchart TD\na --> b\n```\n끝".into(), "흐름: (순서도) 끝"),
            ("```mermaid\nsequenceDiagram\n```".into(), "(코드 1줄)"),
            ("1. ```mermaid\n   graph LR\n   ```".into(), "1. (코드 1줄)"),
        ] {
            assert_eq!(reply_glance(&preview, false), glance, "{preview:?}");
        }
    }

    /// Stage 2 addition test 1 (spec 4.5 step 3): marks inside a line go; what only looks like
    /// one stays.
    #[test]
    fn a_glance_drops_inline_marks_and_keeps_what_only_looks_like_them() {
        for (preview, glance) in [
            ("**굵게**", "굵게"),
            ("__굵게__", "굵게"),
            ("*기울임*", "기울임"),
            ("_기울임_", "기울임"),
            ("~~지움~~", "지움"),
            ("**결론**은 통과예요", "결론은 통과예요"),
            ("***둘 다***", "둘 다"),
            ("*바깥 **안쪽** 끝*", "바깥 안쪽 끝"),
            ("(*괄호 안*)", "(괄호 안)"),
            ("`코드`", "코드"),
            ("`` a`b ``", "a`b"),
            ("`**그대로**`", "**그대로**"),
            ("`닫히지 않은", "`닫히지 않은"),
            ("[문서](https://docs.example.com/a_b)", "문서"),
            ("[**굵은** 링크](https://x.test)", "굵은 링크"),
            ("[괄호 (주소)](https://x.test/a_(b))", "괄호 (주소)"),
            ("![화면](shot.png) 보세요", "(그림) 보세요"),
            ("<https://example.com/a_b_c>", "https://example.com/a_b_c"),
            ("https://example.com/_a_ 그대로", "https://example.com/_a_ 그대로"),
            ("\\*별\\* \\_밑줄\\_ \\# \\`", "*별* _밑줄_ # `"),
            ("\\가", "\\가"),
            // Kept as they are.
            ("file_name_here", "file_name_here"),
            ("2*3*4", "2*3*4"),
            ("a * b", "a * b"),
            ("*홀로", "*홀로"),
            ("값_", "값_"),
            ("[대괄호]만", "[대괄호]만"),
            ("~물결~", "~물결~"),
            ("<b>태그</b>", "<b>태그</b>"),
        ] {
            assert_eq!(reply_glance(preview, false), glance, "{preview:?}");
        }
    }

    /// Stage 2 addition test 1 (spec 4.5 step 4): one paragraph; after the end of a sentence a
    /// space, else ` · `; a list always after ` · `; blank lines and runs of spaces go.
    #[test]
    fn a_glance_joins_its_lines_into_one_paragraph() {
        for (preview, glance) in [
            ("끝.\n다음", "끝. 다음"),
            ("왜?\n다음", "왜? 다음"),
            ("좋아요!\n다음", "좋아요! 다음"),
            ("그리고…\n다음", "그리고… 다음"),
            ("결과:\n다음", "결과: 다음"),
            ("끝。\n다음", "끝。 다음"),
            ("(참고)\n다음", "(참고) 다음"),
            ("제목\n다음", "제목 · 다음"),
            ("쉼표,\n다음", "쉼표, · 다음"),
            ("끝.\n- 목록", "끝. · 목록"),
            ("하나\n\n\n둘", "하나 · 둘"),
            ("  여러   칸의    공백  ", "여러 칸의 공백"),
            ("**굵게.**\n다음", "굵게. 다음"),
        ] {
            assert_eq!(reply_glance(preview, false), glance, "{preview:?}");
        }
    }

    /// Stage 2 addition test 1 (spec 4.5 step 5): a cut preview loses its last word and ends in
    /// `…`; a whole one has no `…`.
    #[test]
    fn a_cut_glance_drops_its_last_word_and_ends_in_an_ellipsis() {
        for (preview, truncated, glance) in [
            ("모두 통과였어요. 그래서 계획한 방식 그", true, "모두 통과였어요. 그래서 계획한 방식…"),
            ("모두 통과였어요. 그래서 계획한 방식 그", false, "모두 통과였어요. 그래서 계획한 방식 그"),
            ("끝까지 온 글이에요.", false, "끝까지 온 글이에요."),
            // What is left at the end: ` ·`, `,` and spaces go before the `…`.
            ("하나\n둘", true, "하나…"),
            ("사과, 배", true, "사과…"),
            ("- 하나\n- 둘", true, "하나…"),
            // No space in the last 20 characters: the long word stays whole.
            ("주소는 abcdefghijklmnopqrstuvwxyz", true, "주소는 abcdefghijklmnopqrstuvwxyz…"),
            ("가나다라마바사아자차카타파하가나다라마바사", true, "가나다라마바사아자차카타파하가나다라마바사…"),
            // A space just inside the last 20.
            ("앞 abcdefghijklmnopqrs", true, "앞…"),
            ("앞 abcdefghijklmnopqrst", true, "앞 abcdefghijklmnopqrst…"),
            // Cut inside a code block: the code is already one piece; nothing more goes.
            ("예:\n```\nlet a = 1;\nlet b", true, "예: (코드 2줄)…"),
            // And when the block is closed, but last.
            ("예:\n```\na\nb\n```", true, "예: (코드 2줄)…"),
            ("예:\n```\na\nb\n```\n\n", true, "예: (코드 2줄)…"),
            ("예:\n```\na\n```\n---", true, "예: (코드 1줄)…"),
            ("예:\n```\na\n```\n**", true, "예: (코드 1줄)…"),
            ("1. ```\na\n```", true, "1. (코드 1줄)…"),
            ("```\na\n```\n그래서 이", true, "(코드 1줄) 그래서…"),
            ("```\na\n```\n그래서", true, "(코드 1줄)…"),
            // Only like one.
            ("예: (코드 2줄)", true, "예: (코드…"),
            ("예:\n```chart\n{\"title\":\"응답 시간 비교\",\"x\":[\"a", true, "예: (차트: 응답 시간 비교)…"),
            ("예:\n```chart\n{\"title\":\"응답 시", true, "예: (차트)…"),
            ("예:\n```mermaid\nflowchart TD\n  a[\"글", true, "예: (순서도)…"),
            ("예:\n```mermaid\n%% 흐름\nflowch", true, "예: (코드 2줄)…"),
        ] {
            assert_eq!(reply_glance(preview, truncated), glance, "{preview:?} {truncated}");
        }
    }

    /// Spec 4.5 step 5: the `**`, `~~`, backtick and `[` the cut leaves open on its last line go;
    /// whole, the same reply keeps them as written (step 3).
    #[test]
    fn a_cut_glance_drops_the_marks_its_cut_left_open() {
        for (preview, cut, whole) in [
            ("결과: **모두 통과였어요. 그래서 계획한 방식 그", "결과: 모두 통과였어요. 그래서 계획한 방식…", None),
            ("~~지운 줄이 길게 이어지다 그", "지운 줄이 길게 이어지다…", None),
            ("명령은 `cargo test --workspace 그", "명령은 cargo test --workspace…", None),
            ("명령은 ``cargo test --workspace 그", "명령은 cargo test --workspace…", None),
            ("[글", "글…", None),
            ("참고: [설계 문서와 결정 그", "참고: 설계 문서와 결정…", None),
            ("**바깥 [링크 글 그", "바깥 링크 글…", None),
            ("***둘 다 굵게 그", "둘 다 굵게…", None),
            // The cut is the very end of a mark.
            ("결과 **", "결과…", None),
            // Cut in a link's address: its text stays, as a whole link's would.
            ("[설계 문서 보기](https://docs.example.com/a_b", "설계 문서…", None),
            ("![화면](shot.p", "(그림)…", None),
            // The last line of a table, a list, a quote.
            ("| a | **굵 그", "a · 굵…", Some("a · **굵 그")),
            ("- `목록의 코드 그", "목록의 코드…", Some("`목록의 코드 그")),
            ("> ~~인용 안 그", "인용 안…", Some("~~인용 안 그")),
            // Blank lines after the cut line: still that line.
            ("**모두\n\n", "모두…", Some("**모두")),
            // What pairs still pairs.
            ("**굵게** 그리고 ~~지움 그", "굵게 그리고 지움…", Some("굵게 그리고 ~~지움 그")),
            // Single marks never pair across a cut, so they stay.
            ("2*3*4 file_name_here *홀로 그", "2*3*4 file_name_here *홀로…", None),
            // Marks pair within a line: an earlier line's are not the cut's.
            ("**앞 줄\n뒤 줄 그", "**앞 줄 · 뒤 줄…", Some("**앞 줄 · 뒤 줄 그")),
        ] {
            assert_eq!(reply_glance(preview, true), cut, "{preview:?}");
            assert_eq!(reply_glance(preview, false), whole.unwrap_or(preview), "{preview:?}");
        }
    }

    /// Stage 2 addition test 1 (spec 4.5 step 1, 5.2): direction and zero-width characters go
    /// before anything else; an empty reply says so.
    #[test]
    fn a_glance_has_no_hidden_characters_and_an_empty_one_says_so() {
        let written = "**굵\u{200B}게**\u{202E}txt.exe\u{2066} 끝\u{FEFF}\u{200D}\r\n- 목\u{2060}록\u{7}";
        assert_eq!(reply_glance(written, false), "굵게txt.exe 끝 · 목록");
        // A zero-width character doesn't keep a mark from pairing.
        assert_eq!(reply_glance("*\u{200B}기울임*", false), "기울임");
        for empty in ["", "   ", "\n\n", "---", "\u{200B}\u{202E}", "|---|---|", "> "] {
            assert_eq!(reply_glance(empty, false), "빈 답장이에요", "{empty:?}");
            assert_eq!(reply_glance(empty, true), "빈 답장이에요", "{empty:?}");
        }
    }

    /// Stage 2 addition test 1 (spec 4.5 "예"): the two replies of the capture read as written.
    #[test]
    fn the_two_replies_of_the_capture_read_as_the_spec_writes_them() {
        let release = "**0.3.4 릴리스**를 냈고, 이 PC 백엔드도 `0.3.4`로 다시 켜져 정상으로 돌고 있어요.\n\n\
                       ## 0.3.4\n\n\
                       - 릴리스 빌드가 성공해서 Mac·Windows 앱 zip과 헤드리스 실행 파일까지 **8개 파일**이 올라갔어요.\n\n\
                       릴리스 노트도 정리했어요.\n";
        assert!(release.chars().count() <= crate::inbox::PREVIEW_CHARS, "whole: not cut");
        assert_eq!(
            reply_glance(release, false),
            "0.3.4 릴리스를 냈고, 이 PC 백엔드도 0.3.4로 다시 켜져 정상으로 돌고 있어요. 0.3.4 · 릴리스 빌드가 \
             성공해서 Mac·Windows 앱 zip과 헤드리스 실행 파일까지 8개 파일이 올라갔어요. 릴리스 노트도 정리했어요."
        );

        // Cut as the backend cuts it (`daemon/inbox.rs`): the first `PREVIEW_CHARS` characters.
        let rename = "## 이름 바꾸기 시험\n\n\
                      Windows에서 `wovi.exe`를 켜 둔 채로 이름을 바꾸는 시험을 부탁했어요.\n\n\
                      ```powershell\nRename-Item wovi.exe wovi-old.exe\n```\n\n\
                      보내 주신 결과:\n**모두 통과**였어요.\n\
                      실행 중인 앱이 자기 이름을 바꿀 수 있었고, 새 복사본도 *20초 안에* 켜졌어요.\n\
                      그래서 계획한 방식 그대로 업데이트를 넣을게요.\n";
        let preview: String = rename.chars().take(crate::inbox::PREVIEW_CHARS).collect();
        let truncated = rename.chars().count() > crate::inbox::PREVIEW_CHARS;
        assert!(truncated && preview.ends_with("계획한 방식 그"), "{preview:?}");
        let glance = reply_glance(&preview, truncated);
        assert_eq!(
            glance,
            "이름 바꾸기 시험 · Windows에서 wovi.exe를 켜 둔 채로 이름을 바꾸는 시험을 부탁했어요. (코드 1줄) \
             보내 주신 결과: 모두 통과였어요. 실행 중인 앱이 자기 이름을 바꿀 수 있었고, 새 복사본도 20초 안에 \
             켜졌어요. 그래서 계획한 방식…"
        );
        // The spec writes its start short (`…`): the rest is exactly as written.
        assert!(glance.ends_with(
            " 보내 주신 결과: 모두 통과였어요. 실행 중인 앱이 자기 이름을 바꿀 수 있었고, 새 복사본도 20초 안에 \
             켜졌어요. 그래서 계획한 방식…"
        ));
    }
}
