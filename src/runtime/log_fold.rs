//! Which lines of a log fold into others when shown (reply-rules spec 5.2): an agent's last text
//! after it answered its turn's request with `reply_message`, and an answer that only repeats the
//! text before it. One judgment for the app and the web console, which gets it with the log.

use std::collections::HashMap;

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

/// The lines of a run of steps and texts, each with the kind the app gives it: a failed tool call
/// logged as an `Error` is a `ToolResult` there.
type Run<'a> = Vec<(LogKind, &'a LogEntry)>;

/// Whether the `Error` line `log[i]` is a failed tool call of a log written before those were
/// results (the app shows it as a step of the turn).
fn is_tool_failure(log: &[LogEntry], i: usize, run: &Run) -> bool {
    let count = |kind| run.iter().filter(|(k, _)| *k == kind).count();
    log[i].peer.is_none()
        && !log[i].text.starts_with('■')
        && count(LogKind::Tool) > count(LogKind::ToolResult)
        && log[i + 1..]
            .iter()
            .find(|e| e.kind != LogKind::Error)
            .is_some_and(|e| is_work(e.kind) || e.kind == LogKind::Assistant)
}

/// Whether a tool result goes back to a call above the line that cut the steps it ran in (a
/// `reply_message` call is cut by the answer it logs): then it isn't a step after the lines
/// that follow the cut.
fn joins_earlier(log: &[LogEntry], i: usize, run: &Run, earlier_steps: bool) -> bool {
    let result = &log[i];
    match &result.call_id {
        Some(id) => {
            let is_call = |e: &&LogEntry| e.kind == LogKind::Tool && e.call_id.as_ref() == Some(id);
            !run.iter().any(|(_, e)| is_call(e)) && log[..i].iter().any(|e| is_call(&e))
        }
        None => run.is_empty() && earlier_steps,
    }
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
    let judged = |e: &LogEntry| running_turn.is_none_or(|t| e.turn_id != Some(t));
    let mut turn_req: HashMap<u64, ReqId> = HashMap::new();
    for e in log {
        if let (Some(t), Some(r)) = (e.turn_id, e.turn_req) {
            turn_req.entry(t).or_insert(r);
        }
    }

    // First pass, as the app reads the log: the answers (runs of texts after the last step) and
    // the sent answers that repeat the text right before them.
    let mut answers: Vec<Vec<usize>> = Vec::new();
    let mut delivered: Vec<FoldMark> = Vec::new();
    let mut last_text: Option<usize> = None;
    let mut run: Run = Vec::new();
    let mut run_at: Vec<usize> = Vec::new();
    let mut earlier_steps = false;
    let flush = |run: &mut Run,
                 run_at: &mut Vec<usize>,
                 answers: &mut Vec<Vec<usize>>,
                 last_text: &mut Option<usize>,
                 earlier_steps: &mut bool| {
        let start = run.iter().rposition(|(kind, _)| is_work(*kind)).map_or(0, |w| w + 1);
        *earlier_steps |= start > 0;
        let texts = run_at.split_off(start);
        run.clear();
        run_at.clear();
        if let Some(&last) = texts.last() {
            *last_text = Some(last);
            answers.push(texts);
        }
    };
    for (i, e) in log.iter().enumerate() {
        if e.kind == LogKind::Error && is_tool_failure(log, i, &run) {
            run.push((LogKind::ToolResult, e));
            run_at.push(usize::MAX);
            continue;
        }
        if is_work(e.kind) {
            if e.kind == LogKind::ToolResult && joins_earlier(log, i, &run, earlier_steps) {
                continue;
            }
            run.push((e.kind, e));
            run_at.push(usize::MAX);
            continue;
        }
        if e.kind == LogKind::Assistant {
            run.push((e.kind, e));
            run_at.push(i);
            continue;
        }
        flush(&mut run, &mut run_at, &mut answers, &mut last_text, &mut earlier_steps);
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
    flush(&mut run, &mut run_at, &mut answers, &mut last_text, &mut earlier_steps);

    // Then the closing texts, now that what came after them in the turn is known.
    let mut marks = Vec::new();
    for texts in answers {
        let first = &log[texts[0]];
        let Some(turn) = first.turn_id.filter(|_| judged(first)) else { continue };
        if !texts.iter().all(|&t| same_turn(&log[t], first)) {
            continue;
        }
        let Some(&req) = turn_req.get(&turn) else { continue };
        let Some(reply) = log[..texts[0]]
            .iter()
            .rev()
            .find(|e| e.kind == LogKind::ReplyOut && same_turn(e, first) && e.req_id == Some(req))
        else {
            continue;
        };
        if delivered.iter().any(|d| d.seq == reply.seq) {
            continue;
        }
        let bodies: Vec<String> = texts.iter().map(|&t| normalize_body(&log[t].text)).collect();
        let joined = normalize_body(&bodies.join("\n\n"));
        let last = texts[texts.len() - 1];
        let sent_again = delivered.iter().any(|d| texts.iter().any(|&t| log[t].seq == d.into))
            || log[last + 1..].iter().any(|e| {
                e.kind == LogKind::ReplyOut && same_turn(e, first) && {
                    let body = normalize_body(reply_body(e));
                    body == joined || bodies.contains(&body)
                }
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
