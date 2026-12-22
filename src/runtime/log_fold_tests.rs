//! `fold_marks` (reply-rules spec 8, tests 19–26).

use super::*;

const R: ReqId = 5;

fn line(seq: u64, kind: LogKind, text: &str, turn: Option<u64>) -> LogEntry {
    LogEntry { seq, kind, text: text.into(), turn_id: turn, ..Default::default() }
}

fn request(seq: u64, turn: u64) -> LogEntry {
    LogEntry {
        req_id: Some(R),
        peer: Some("lead".into()),
        turn_req: Some(R),
        ..line(seq, LogKind::RequestIn, "← lead (req 5): do it", Some(turn))
    }
}

fn answer(seq: u64, req: ReqId, body: &str, turn: Option<u64>) -> LogEntry {
    let text = format!("→ lead (req {req}): {body}");
    LogEntry { req_id: Some(req), peer: Some("lead".into()), ..line(seq, LogKind::ReplyOut, &text, turn) }
}

fn text(seq: u64, body: &str, turn: Option<u64>) -> LogEntry {
    line(seq, LogKind::Assistant, body, turn)
}

fn step(seq: u64, kind: LogKind, call: &str, turn: u64) -> LogEntry {
    LogEntry { call_id: Some(call.into()), ..line(seq, kind, "↩ reply_message", Some(turn)) }
}

fn end(seq: u64, turn: u64) -> LogEntry {
    line(seq, LogKind::System, "턴 종료 · 3s", Some(turn))
}

fn mark(seq: u64, into: u64, kind: FoldKind) -> FoldMark {
    FoldMark { seq, into, kind }
}

/// A turn of request R that answers it with `reply_message`, then writes `last`.
fn replied_then(last: &str) -> Vec<LogEntry> {
    vec![
        request(1, 1),
        step(2, LogKind::Tool, "c1", 1),
        answer(3, R, "the result", Some(1)),
        step(4, LogKind::ToolResult, "c1", 1),
        text(5, last, Some(1)),
        end(6, 1),
    ]
}

#[test]
fn a_text_after_the_answer_folds_under_it() {
    assert_eq!(fold_marks(&replied_then("정리했어요"), None), [mark(5, 3, FoldKind::Closing)]);
}

#[test]
fn a_turn_of_replies_folds_by_the_request_it_works_on() {
    let reply_in = LogEntry {
        req_id: Some(9),
        peer: Some("helper".into()),
        turn_req: Some(R),
        ..line(1, LogKind::ReplyIn, "← helper 답장 (req 9): found it", Some(2))
    };
    let log = vec![reply_in, answer(2, R, "the result", Some(2)), text(3, "다 됐어요", Some(2))];
    assert_eq!(fold_marks(&log, None), [mark(3, 2, FoldKind::Closing)]);
}

#[test]
fn a_finishing_turn_folds_too() {
    let opening = LogEntry {
        req_id: Some(R),
        turn_req: Some(R),
        ..line(1, LogKind::System, "req 5: 더 기다릴 답장이 없어서 마무리하는 턴이에요", Some(3))
    };
    let log = vec![opening, answer(2, R, "the result", Some(3)), text(3, "마무리했어요", Some(3)), end(4, 3)];
    assert_eq!(fold_marks(&log, None), [mark(3, 2, FoldKind::Closing)]);
}

#[test]
fn a_text_that_says_what_the_answer_said_is_marked_same() {
    assert_eq!(fold_marks(&replied_then("  the result\r\n"), None), [mark(5, 3, FoldKind::SameAsReply)]);
}

#[test]
fn the_last_text_sent_as_the_answer_is_delivered_after_the_end_line() {
    let log = vec![request(1, 1), text(2, "done", Some(1)), end(3, 1), answer(4, R, "done", Some(1))];
    assert_eq!(fold_marks(&log, None), [mark(4, 2, FoldKind::Delivered)]);
}

#[test]
fn an_answer_to_another_request_folds_nothing() {
    let log = vec![request(1, 1), answer(2, 7, "for Q", Some(1)), text(3, "still on R", Some(1)), end(4, 1)];
    assert!(fold_marks(&log, None).is_empty());
}

#[test]
fn a_text_sent_again_later_in_the_turn_stays_a_card() {
    let log = vec![
        request(1, 1),
        answer(2, R, "the result", Some(1)),
        text(3, "more", Some(1)),
        end(4, 1),
        answer(5, 8, "more", Some(1)),
    ];
    assert_eq!(fold_marks(&log, None), [mark(5, 3, FoldKind::Delivered)]);
}

#[test]
fn lines_without_their_turn_or_its_request_fold_nothing() {
    // Older logs: no turn ids.
    let mut old = replied_then("정리했어요");
    for e in &mut old {
        e.turn_id = None;
    }
    assert!(fold_marks(&old, None).is_empty());
    // Turn ids, but no line says the turn's request.
    let mut unknown = replied_then("정리했어요");
    unknown[0].turn_req = None;
    assert!(fold_marks(&unknown, None).is_empty());
    // The text is of the next turn.
    let log = vec![request(1, 1), answer(2, R, "the result", Some(1)), text(3, "a new turn", Some(2))];
    assert!(fold_marks(&log, None).is_empty());
}

#[test]
fn delivered_needs_one_turn_only_when_both_lines_know_theirs() {
    // An older backend logged the automatic answer without a turn.
    let log = vec![request(1, 1), text(2, "done", Some(1)), answer(3, R, "done", None)];
    assert_eq!(fold_marks(&log, None), [mark(3, 2, FoldKind::Delivered)]);
    let log = vec![text(1, "done", Some(1)), answer(2, R, "done", Some(2))];
    assert!(fold_marks(&log, None).is_empty());
    // As before turn ids: by the text alone.
    let log = vec![text(1, "done", None), answer(2, R, "done", None)];
    assert_eq!(fold_marks(&log, None), [mark(2, 1, FoldKind::Delivered)]);
}

#[test]
fn the_running_turn_is_judged_once_it_ends() {
    let log = replied_then("정리했어요");
    assert!(fold_marks(&log, Some(1)).is_empty());
    assert_eq!(fold_marks(&log, Some(2)), [mark(5, 3, FoldKind::Closing)]);
    assert_eq!(fold_marks(&log, None), [mark(5, 3, FoldKind::Closing)]);
}

#[test]
fn texts_go_under_the_answer_to_the_turns_request() {
    let log = vec![
        request(1, 1),
        answer(2, 7, "for Q", Some(1)),
        answer(3, R, "for R", Some(1)),
        text(4, "one", Some(1)),
        text(5, "two", Some(1)),
        end(6, 1),
    ];
    assert_eq!(fold_marks(&log, None), [mark(4, 3, FoldKind::Closing), mark(5, 3, FoldKind::Closing)]);
}

#[test]
fn only_the_texts_after_the_last_step_fold() {
    let log = vec![
        request(1, 1),
        answer(2, R, "the result", Some(1)),
        text(3, "checking once more", Some(1)),
        step(4, LogKind::Tool, "c2", 1),
        step(5, LogKind::ToolResult, "c2", 1),
        text(6, "all good", Some(1)),
    ];
    assert_eq!(fold_marks(&log, None), [mark(6, 2, FoldKind::Closing)]);
}

#[test]
fn the_head_of_an_answer_is_cut_by_the_name() {
    let e = LogEntry { peer: Some("a: b".into()), ..line(1, LogKind::ReplyOut, "→ a: b (req 3): body: x", None) };
    assert_eq!(reply_body(&e), "body: x");
    let old = line(1, LogKind::ReplyOut, "→ lead (req 3): body", None);
    assert_eq!(reply_body(&old), "body");
}

#[test]
fn kinds_have_the_names_of_the_web_console() {
    let names: Vec<String> = [FoldKind::Closing, FoldKind::SameAsReply, FoldKind::Delivered]
        .iter()
        .map(|k| serde_json::to_string(k).unwrap())
        .collect();
    assert_eq!(names, ["\"closing\"", "\"same\"", "\"delivered\""]);
}

#[test]
fn a_failed_call_logged_as_an_error_is_a_step() {
    // Logs from before failed calls were results.
    let failed = |seq| line(seq, LogKind::Error, "command failed", Some(1));
    let log = vec![
        request(1, 1),
        step(2, LogKind::Tool, "c1", 1),
        failed(3),
        text(4, "그래도 이렇게 했어요", Some(1)),
        end(5, 1),
    ];
    assert!(fold_marks(&log, None).is_empty());
    let log = vec![
        request(1, 1),
        answer(2, R, "the result", Some(1)),
        step(3, LogKind::Tool, "c1", 1),
        failed(4),
        step(5, LogKind::Tool, "c2", 1),
        failed(6),
        text(7, "다시 했어요", Some(1)),
        end(8, 1),
    ];
    assert_eq!(fold_marks(&log, None), [mark(7, 2, FoldKind::Closing)]);
    // The second error has no call left waiting, as the app counts the first as a result: it is a
    // line of its own, and the text after it the answer.
    let log = vec![
        request(1, 1),
        answer(2, R, "the result", Some(1)),
        step(3, LogKind::Tool, "c1", 1),
        failed(4),
        failed(5),
        text(6, "끝", Some(1)),
    ];
    assert_eq!(fold_marks(&log, None), [mark(6, 2, FoldKind::Closing)]);
}

#[test]
fn a_result_goes_back_to_its_call_only_as_the_app_pairs_it() {
    // A second result of a call that already has one stays a step where it came, as the app
    // draws it: the text before it is narration, not part of the closing text.
    let log = vec![
        request(1, 1),
        step(2, LogKind::Tool, "c1", 1),
        answer(3, R, "the result", Some(1)),
        step(4, LogKind::ToolResult, "c1", 1),
        text(5, "checking", Some(1)),
        step(6, LogKind::ToolResult, "c1", 1),
        text(7, "정리했어요", Some(1)),
        end(8, 1),
    ];
    assert_eq!(fold_marks(&log, None), [mark(7, 3, FoldKind::Closing)]);
    let pieces = log_pieces(&log);
    assert!(pieces.contains(&Piece::Steps(vec![1, 3])), "the first result is put back: {pieces:?}");
    assert!(pieces.contains(&Piece::Steps(vec![4, 5])), "the second is a step: {pieces:?}");
}

/// Steer spec 6, S8: the stopped turn, the words that joined, and the turn that goes on.
#[test]
fn words_that_joined_running_work_part_the_two_turns() {
    let joined =
        LogEntry { turn_req: Some(R), joined: true, ..line(4, LogKind::UserIn, "다른 폴더를 봐 줘", Some(2)) };
    let log = vec![
        request(1, 1),
        step(2, LogKind::Tool, "c1", 1),
        text(3, "보는 중", Some(1)),
        joined,
        // The stopped turn's last lines come after the words.
        step(5, LogKind::ToolResult, "c1", 1),
        text(6, "쓰다 만 글", Some(1)),
        line(7, LogKind::System, "↪ 하던 단계를 멈추고 덧붙인 말로 이어서 해요", Some(1)),
        step(8, LogKind::Tool, "c2", 2),
        answer(9, R, "the result", Some(2)),
        step(10, LogKind::ToolResult, "c2", 2),
        text(11, "정리했어요", Some(2)),
        end(12, 2),
    ];
    // The answer's closing text folds in its own turn; nothing of the stopped turn does.
    assert_eq!(fold_marks(&log, None), [mark(11, 9, FoldKind::Closing)]);
    let pieces = log_pieces(&log);
    let steps: Vec<_> = pieces.iter().filter(|p| matches!(p, Piece::Steps(_))).cloned().collect();
    assert_eq!(steps, [Piece::Steps(vec![1, 4]), Piece::Steps(vec![7, 9])], "{pieces:?}");
    let at = |seq: usize| pieces.iter().position(|p| *p == Piece::Line(seq - 1)).unwrap();
    assert!(at(4) < at(7), "{pieces:?}");
}
