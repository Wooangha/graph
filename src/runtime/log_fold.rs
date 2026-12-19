//! Which lines of a log fold into others when shown (reply-rules spec 5.2): an agent's last text
//! after it answered its turn's request with `reply_message`, and an answer that only repeats the
//! text before it. One judgment for the app and the web console, which gets it with the log: both
//! read the log the same way first ([`log_pieces`]), and the app draws those pieces.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::types::{LogEntry, LogKind, ReqId};

/// How a line folds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FoldKind {
    /// The text after the turn answered its request: it goes under that answer, closed.
    #[serde(rename = "closing")]
    Closing,
    /// The same, but it says what the answer says: it isn't shown at all.
    #[serde(rename = "same")]
    SameAsReply,
    /// An answer that sent the text before it (the turn's last text as its answer): it shows as a
    /// small mark under that text.
    #[serde(rename = "delivered")]
    Delivered,
}

/// Line `seq` folds into line `into` as `kind`: for `Closing` and `SameAsReply` the line is an
/// `Assistant` and `into` the `ReplyOut` it goes under; for `Delivered` the line is the `ReplyOut`
/// and `into` the `Assistant` it repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoldMark {
    pub seq: u64,
    pub into: u64,
    pub kind: FoldKind,
}

/// A message body as compared for sameness.
pub fn normalize_body(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

/// The body of a sent answer (`→ {target} (req {id}): {body}`), without that head. The name in
/// `peer` wins over the text, where a name with ": " in it would be misread; older lines are
/// cut at the first ": ".
pub fn reply_body(e: &LogEntry) -> &str {
    let Some(rest) = e.text.strip_prefix("→ ") else { return &e.text };
    if let Some(body) = e.peer.as_deref().and_then(|p| rest.strip_prefix(p)).and_then(|r| r.split_once(": ")) {
        return body.1;
    }
    match rest.split_once(": ") {
        Some((_, body)) => body,
        None => rest.split_once(':').map_or(&e.text, |(_, body)| body.trim_start()),
    }
}

fn is_work(kind: LogKind) -> bool {
    matches!(kind, LogKind::Thinking | LogKind::Tool | LogKind::ToolResult)
}

/// The kind a line of a turn's steps shows as: a failed tool call an older log wrote as an `Error`
/// is a result there (only such errors are ever among the steps).
fn step_kind(e: &LogEntry) -> LogKind {
    if e.kind == LogKind::Error { LogKind::ToolResult } else { e.kind }
}

/// One row of an unfolded turn: a step, and for a tool call what it returned.
#[derive(Clone, Copy, Debug)]
pub struct Step<'a> {
    pub entry: &'a LogEntry,
    pub result: Option<&'a LogEntry>,
}

/// Puts every tool result on the row of its call. Entries carry the call's id; older logs do not,
/// and there a result is only matched when a single call can be meant. With several calls open at
/// once the results stay on their own rows rather than show up under the wrong call.
pub fn pair_steps<'a>(steps: impl IntoIterator<Item = &'a LogEntry>) -> Vec<Step<'a>> {
    let mut out: Vec<Step> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    // Results still to come for calls that could not be told apart.
    let mut unclear = 0usize;
    for e in steps {
        if step_kind(e) == LogKind::ToolResult {
            let call = match &e.call_id {
                Some(id) => open.iter().rposition(|&i| out[i].entry.call_id.as_ref() == Some(id)),
                None if unclear > 0 => {
                    unclear -= 1;
                    None
                }
                None if open.len() > 1 => {
                    unclear = open.len() - 1;
                    open.clear();
                    None
                }
                None => (open.len() == 1).then_some(0),
            };
            if let Some(i) = call {
                out[open.remove(i)].result = Some(e);
                continue;
            }
            // Nothing to show, and no call to show it on.
            if e.kind == LogKind::ToolResult && e.text.trim().is_empty() {
                continue;
            }
        } else if e.kind == LogKind::Tool {
            open.push(out.len());
        }
        out.push(Step { entry: e, result: None });
    }
    out
}

/// A piece of a log as the activity log shows it, before anything folds. Indices are into the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// A turn's work folded into one row: its steps and the texts between them, in order, and the
    /// results that came after a cut, put back with their call.
    Steps(Vec<usize>),
    /// The texts after the last step of a run (all of a run without steps): the answer, a card each.
    Texts(Vec<usize>),
    /// Any other line: a card of its own.
    Line(usize),
}

/// How far back (in folded turns) a result looks for its call: calls running side by side may be
/// a few cuts back, not more.
const CALL_TURNS_BACK: usize = 20;

/// Whether the `Error` line `log[i]` is a failed tool call of a log written before those were
/// results: a call is waiting for its result and the agent carried on afterwards.
fn is_tool_failure(log: &[LogEntry], i: usize, run: &[usize]) -> bool {
    let count = |kind| run.iter().filter(|&&j| step_kind(&log[j]) == kind).count();
    log[i].peer.is_none()
        && !log[i].text.starts_with('■')
        && count(LogKind::Tool) > count(LogKind::ToolResult)
        && log[i + 1..]
            .iter()
            .find(|e| e.kind != LogKind::Error)
            .is_some_and(|e| is_work(e.kind) || e.kind == LogKind::Assistant)
}

/// A message that came in, or a card of one that was sent, cuts the run of steps where it stands.
/// A call that was still going then gets its result afterwards: puts result `log[i]` on it, in the
/// turn above the cut. False when its call is not up there.
fn join_earlier_call(log: &[LogEntry], i: usize, run: &[usize], pieces: &mut [Piece]) -> bool {
    let result = &log[i];
    let mut turns = pieces.iter_mut().rev().filter_map(|p| match p {
        Piece::Steps(steps) => Some(steps),
        _ => None,
    });
    let steps = if result.call_id.is_some() {
        let is_call = |j: &usize| log[*j].kind == LogKind::Tool && log[*j].call_id == result.call_id;
        if run.iter().any(is_call) {
            return false;
        }
        turns.take(CALL_TURNS_BACK).find(|steps| steps.iter().any(is_call))
    } else {
        // Older logs don't name the call: only the step right before the cut can be meant.
        turns.next().filter(|_| run.is_empty())
    };
    let Some(steps) = steps else { return false };
    steps.push(i);
    let joined = pair_steps(steps.iter().map(|&j| &log[j])).iter().all(|s| s.entry.seq != result.seq);
    if !joined {
        steps.pop();
    }
    joined
}

/// Closes the run of steps and texts collected so far: everything up to its last step is a turn,
/// the texts after it are the answer.
fn flush(log: &[LogEntry], run: &mut Vec<usize>, pieces: &mut Vec<Piece>) {
    let start = run.iter().rposition(|&j| is_work(step_kind(&log[j]))).map_or(0, |w| w + 1);
    let texts = run.split_off(start);
    if !run.is_empty() {
        pieces.push(Piece::Steps(std::mem::take(run)));
    }
    if !texts.is_empty() {
        pieces.push(Piece::Texts(texts));
    }
}

/// How `log` reads as cards: steps (`Thinking`, `Tool`, `ToolResult`) fold into turns with the
/// texts between them, the texts after a turn's last step are its answer, and every other line
/// is a card. The activity log draws these, under any filter; the folds are judged on them.
pub fn log_pieces(log: &[LogEntry]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    for (i, e) in log.iter().enumerate() {
        if e.kind == LogKind::Error && is_tool_failure(log, i, &run) {
            run.push(i);
            continue;
        }
        if is_work(e.kind) {
            if e.kind == LogKind::ToolResult && join_earlier_call(log, i, &run, &mut pieces) {
                continue;
            }
            run.push(i);
            continue;
        }
        if e.kind == LogKind::Assistant {
            run.push(i);
            continue;
        }
        flush(log, &mut run, &mut pieces);
        pieces.push(Piece::Line(i));
    }
    flush(log, &mut run, &mut pieces);
    pieces
}

/// Both lines are of one turn: only when both know theirs.
fn same_turn(a: &LogEntry, b: &LogEntry) -> bool {
    a.turn_id.is_some() && a.turn_id == b.turn_id
}

/// The folds of `log`, one per line that folds, by `seq`.
/// Lines of `running_turn` aren't judged: its last text isn't known yet.
///
/// The turn's answer is the run of `Assistant` lines after its last step, as the app shows it. It
/// folds under the turn's `ReplyOut` when that answered the turn's own request (`turn_req`) earlier
/// in the turn, and no later answer of the turn sent the same text (that one is `Delivered`).
pub fn fold_marks(log: &[LogEntry], running_turn: Option<u64>) -> Vec<FoldMark> {
    fold_marks_in(log, &log_pieces(log), running_turn)
}

/// [`fold_marks`] for a log already read as `pieces` ([`log_pieces`] of the same log).
pub fn fold_marks_in(log: &[LogEntry], pieces: &[Piece], running_turn: Option<u64>) -> Vec<FoldMark> {
    let judged = |e: &LogEntry| running_turn.is_none_or(|t| e.turn_id != Some(t));
    let mut turn_req: HashMap<u64, ReqId> = HashMap::new();
    // The answers each turn sent, in order.
    let mut sent: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, e) in log.iter().enumerate() {
        if let (Some(t), Some(r)) = (e.turn_id, e.turn_req) {
            turn_req.entry(t).or_insert(r);
        }
        if let (LogKind::ReplyOut, Some(t)) = (e.kind, e.turn_id) {
            sent.entry(t).or_default().push(i);
        }
    }

    // First, as the app shows the log: the answers, and the sent answers that repeat the text
    // right before them.
    let mut answers: Vec<&[usize]> = Vec::new();
    let mut delivered: Vec<FoldMark> = Vec::new();
    let mut last_text: Option<usize> = None;
    for piece in pieces {
        match piece {
            Piece::Steps(_) => {}
            Piece::Texts(texts) => {
                last_text = texts.last().copied();
                answers.push(texts);
            }
            Piece::Line(i) => {
                let e = &log[*i];
                match e.kind {
                    LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn => last_text = None,
                    LogKind::ReplyOut => {
                        let text = last_text.take().map(|t| &log[t]);
                        let repeats = text.filter(|t| {
                            let body = normalize_body(&t.text);
                            !body.is_empty() && body == normalize_body(reply_body(e))
                        });
                        // Lines of two turns that both know theirs are not one answer.
                        let apart = |t: &LogEntry| t.turn_id.is_some() && e.turn_id.is_some() && t.turn_id != e.turn_id;
                        if let Some(t) = repeats.filter(|t| !apart(t) && judged(t) && judged(e)) {
                            delivered.push(FoldMark { seq: e.seq, into: t.seq, kind: FoldKind::Delivered });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Then the closing texts, now that what came after them in the turn is known.
    let delivered_lines: HashSet<u64> = delivered.iter().map(|d| d.seq).collect();
    let delivered_texts: HashSet<u64> = delivered.iter().map(|d| d.into).collect();
    let mut marks = Vec::new();
    for texts in answers {
        let first = &log[texts[0]];
        let Some(turn) = first.turn_id.filter(|_| judged(first)) else { continue };
        if !texts.iter().all(|&t| same_turn(&log[t], first)) {
            continue;
        }
        let Some(&req) = turn_req.get(&turn) else { continue };
        let Some(turn_sent) = sent.get(&turn) else { continue };
        let Some(reply) =
            turn_sent.iter().rev().filter(|&&j| j < texts[0]).map(|&j| &log[j]).find(|e| e.req_id == Some(req))
        else {
            continue;
        };
        if delivered_lines.contains(&reply.seq) {
            continue;
        }
        let bodies: Vec<String> = texts.iter().map(|&t| normalize_body(&log[t].text)).collect();
        let joined = normalize_body(&bodies.join("\n\n"));
        let last = texts[texts.len() - 1];
        let sent_again = texts.iter().any(|&t| delivered_texts.contains(&log[t].seq))
            || turn_sent.iter().filter(|&&j| j > last).any(|&j| {
                let body = normalize_body(reply_body(&log[j]));
                body == joined || bodies.contains(&body)
            });
        if sent_again {
            continue;
        }
        let kind = if joined == normalize_body(reply_body(reply)) { FoldKind::SameAsReply } else { FoldKind::Closing };
        marks.extend(texts.iter().map(|&t| FoldMark { seq: log[t].seq, into: reply.seq, kind }));
    }
    marks.extend(delivered);
    marks.sort_by_key(|m| m.seq);
    marks
}

#[cfg(test)]
#[path = "log_fold_tests.rs"]
mod tests;
