//! `JoinedMessages` (steer spec 4): which waiting messages show inside the request they joined.
//! What the engine makes of them is in `steer_tests.rs`.

use super::*;

fn request(id: ReqId, added: &[&str]) -> Request {
    Request { id, added: added.iter().map(|s| s.to_string()).collect(), ..Default::default() }
}

/// Message `id`, which joined `into` at `at`.
fn message(id: ReqId, into: ReqId, words: &str, at: i64) -> Request {
    Request {
        id,
        content: words.into(),
        status: RequestStatus::Cancelled,
        joined_into: Some(into),
        finished_ms: Some(at),
        ..Default::default()
    }
}

/// Request 1's `added_from`, and the messages with no card.
fn paired(requests: &[Request]) -> (Vec<Option<ReqId>>, Vec<ReqId>) {
    let joined = JoinedMessages::of(requests.iter());
    let hidden: Vec<ReqId> = requests.iter().map(|r| r.id).filter(|id| joined.shown_in(*id).is_some()).collect();
    assert_eq!(hidden.len(), joined.len());
    let first = requests.iter().find(|r| r.id == 1);
    (first.map(|r| joined.added_from(r)).unwrap_or_default(), hidden)
}

#[test]
fn a_message_shows_in_the_request_that_has_its_words() {
    let joined = JoinedMessages::of([request(1, &["a"]), message(2, 1, "a", 5)].iter());
    assert_eq!((joined.shown_in(2), joined.shown_in(1), joined.len()), (Some(1), None, 1));

    let asked_by_agent = Request { from: Party::Node(7), to: 8, ..request(1, &["a"]) };
    let cancelled = Request { status: RequestStatus::Cancelled, ..request(2, &[]) };
    let open = Request { open: true, status: RequestStatus::Open, ..message(2, 1, "a", 5) };
    type Case = (&'static str, Vec<Request>, Vec<Option<ReqId>>, Vec<ReqId>);
    let table: Vec<Case> = vec![
        ("usual", vec![request(1, &["a"]), message(2, 1, "a", 5)], vec![Some(2)], vec![2]),
        ("another agent's request", vec![asked_by_agent, message(2, 1, "a", 5)], vec![Some(2)], vec![2]),
        ("the request is gone", vec![message(2, 1, "a", 5)], vec![], vec![]),
        ("its words became a request", vec![request(1, &["x"]), message(2, 1, "a", 5)], vec![None], vec![]),
        ("no words at all", vec![request(1, &[]), message(2, 1, "a", 5)], vec![], vec![]),
        (
            "typed right in, before and after",
            vec![request(1, &["x", "a", "y"]), message(2, 1, "a", 5)],
            vec![None, Some(2), None],
            vec![2],
        ),
        (
            "the same words twice, there once: the first to join",
            vec![request(1, &["a"]), message(2, 1, "a", 9), message(3, 1, "a", 5)],
            vec![Some(3)],
            vec![3],
        ),
        (
            "the same words twice, there twice",
            vec![request(1, &["a", "b", "a"]), message(2, 1, "a", 9), message(3, 1, "a", 5)],
            vec![Some(3), None, Some(2)],
            vec![2, 3],
        ),
        (
            "at the same moment: by number",
            vec![request(1, &["a", "a"]), message(3, 1, "a", 5), message(2, 1, "a", 5)],
            vec![Some(2), Some(3)],
            vec![3, 2],
        ),
        ("cancelled, joined nothing", vec![request(1, &["a"]), cancelled], vec![None], vec![]),
        ("still open (a broken file)", vec![request(1, &["a"]), open], vec![None], vec![]),
    ];
    for (what, requests, from, hidden) in table {
        assert_eq!(paired(&requests), (from, hidden), "{what}");
    }
}

/// A broken file: nothing is hidden in a request that has no card itself.
#[test]
fn messages_that_joined_themselves_or_each_other_keep_their_cards() {
    let with = |added: &str, m: Request| Request { added: vec![added.into()], ..m };
    let itself = vec![with("a", message(1, 1, "a", 5))];
    let each_other = vec![with("b", message(1, 2, "a", 5)), with("a", message(2, 1, "b", 6))];
    // 3 joined 2, which joined 1.
    let chain = vec![request(1, &["b"]), with("c", message(2, 1, "b", 5)), message(3, 2, "c", 6)];
    assert_eq!(paired(&itself).1, [0; 0]);
    assert_eq!(paired(&each_other).1, [0; 0]);
    assert_eq!(paired(&chain).1, [2]);
}

/// Request `id` of the user to agent 5.
fn sent(id: ReqId, status: RequestStatus) -> Request {
    Request { id, to: 5, open: status == RequestStatus::Open, status, ..Default::default() }
}

#[test]
fn retry_applies_only_to_the_last_request_when_it_failed() {
    let failed = sent(4, RequestStatus::Error);
    let older_ok = sent(3, RequestStatus::Answered);
    assert_eq!(retryable_request(5, [&failed, &older_ok].into_iter()), Some((4, RequestStatus::Error)));
    let newer = sent(6, RequestStatus::Open);
    assert_eq!(retryable_request(5, [&failed, &newer].into_iter()), None); // already retried
    assert_eq!(retryable_request(8, [&failed].into_iter()), None); // another node
    let interrupted = sent(7, RequestStatus::Interrupted);
    assert_eq!(retryable_request(5, [&failed, &interrupted].into_iter()), Some((7, RequestStatus::Interrupted)));
}
