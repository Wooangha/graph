//! Answering a request only after the requests sent for it are in (reply-rules spec, stage 1:
//! 2.1–2.3, 3.1, 3.4, 5.1, 5.2's turn ids; its tests 1–13 and 16–18).

use std::sync::Arc;
use std::time::Instant;

use serde_json::json;

use super::health::FailureKind;
use super::resume_tests::{restarted, start, stream, success};
use super::scheduler::{TurnJob, TurnOutcome};
use super::types::LogEntry;
use super::{AgentRuntime, BlockKey, InboxItem, LogKind, Party, RequestStatus, RetryState, RuntimeBlocks, Status};
use crate::model::{Graph, GroupKind, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

const CODEX: BlockKey = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };

/// boss → lead; lead → dev-core (Codex), writer, tester; dev-core → tester. All Claude but dev-core.
struct Team {
    blocks: Arc<RuntimeBlocks>,
    rt: AgentRuntime,
    boss: u64,
    lead: u64,
    core: u64,
    writer: u64,
    tester: u64,
    now: i64,
}

fn agent(g: &mut Graph, name: &str, runtime: Runtime) -> u64 {
    let id = g.add_agent(runtime, 0., 0.);
    let n = g.node_mut(id).unwrap();
    n.name = name.to_string();
    n.timeout_min = 10_000;
    n.max_turn_wall_min = 10_000;
    id
}

fn team() -> Team {
    let mut g = Graph::default();
    let boss = agent(&mut g, "boss", Runtime::ClaudeCli);
    let lead = agent(&mut g, "lead", Runtime::ClaudeCli);
    let core = agent(&mut g, "dev-core", Runtime::CodexCli);
    let writer = agent(&mut g, "writer", Runtime::ClaudeCli);
    let tester = agent(&mut g, "tester", Runtime::ClaudeCli);
    for (from, to) in [(boss, lead), (lead, core), (lead, writer), (lead, tester), (core, tester)] {
        g.add_edge(from, to).unwrap();
    }
    let blocks = Arc::<RuntimeBlocks>::default();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "graph-a");
    rt.sync_graph(&g);
    Team { blocks, rt, boss, lead, core, writer, tester, now: crate::quota::now_secs() }
}

fn only(jobs: Vec<TurnJob>, node: u64) -> TurnJob {
    assert_eq!(jobs.iter().map(|j| j.node.id).collect::<Vec<_>>(), vec![node]);
    jobs.into_iter().next().unwrap()
}

fn job_for(jobs: &[TurnJob], node: u64) -> &TurnJob {
    jobs.iter().find(|j| j.node.id == node).expect("a turn for the node")
}

impl Team {
    fn tick(&self, secs: i64) -> Vec<TurnJob> {
        self.rt.collect_tick_at(self.now + secs)
    }

    fn send(&self, from: u64, to: &str, content: &str) -> u64 {
        self.rt.tool_send(from, to, content).unwrap()["request_id"].as_u64().unwrap()
    }

    fn end(&self, job: &TurnJob, secs: i64) {
        stream(&self.rt, job, &success(job.node.runtime), self.now + secs);
    }

    /// A task for the lead, from the user or (with `from_boss`) from boss, and the lead's turn on it.
    fn task(&self, from_boss: bool, secs: i64) -> (u64, TurnJob) {
        let task = if from_boss {
            self.send(self.boss, "lead", "the task")
        } else {
            self.rt.user_message(self.lead, "the task".into()).unwrap().request_id
        };
        (task, only(self.tick(secs), self.lead))
    }

    fn reply(&self, node: u64, request: u64) -> Result<serde_json::Value, String> {
        self.rt.tool_reply(node, request, "the answer")
    }

    fn open(&self, request: u64) -> bool {
        self.rt.lock().requests[&request].open
    }

    fn log(&self, node: u64) -> Vec<LogEntry> {
        self.rt.lock().nodes[&node].log.clone()
    }

    fn late_lines(&self) -> usize {
        let s = self.rt.lock();
        s.nodes.values().flat_map(|n| &n.log).filter(|e| e.text.contains("늦은 답장")).count()
    }

    fn waiting_lines(&self, node: u64) -> Vec<LogEntry> {
        self.log(node).into_iter().filter(|e| e.kind == LogKind::System && e.text.contains("개를 기다려요")).collect()
    }
}

fn refusal(request: u64, lines: &[String]) -> String {
    format!(
        "Not sent: request {request} still waits for replies to requests you sent for it:\n{}\nYour final message in this turn won't be sent as the answer either.\nEnd your turn now. Their replies start a new turn, and you answer {request} then.\nTo answer without them, take each back first with cancel_request(id). If cancel_request refuses because someone is working on it (or it went to another graph), use cancel_request(id, stop_waiting=true): it keeps working, you stop waiting, and its reply will only be logged.",
        lines.join("\n")
    )
}

/// Tests 1–3 and 17: refused while what was sent for it is open, for the user's request and an
/// agent's alike; the turn ends saying what it waits for; the replies wake the agent, and it answers.
#[test]
fn a_request_is_answered_after_the_replies_for_it_from_start_to_end() {
    for from_boss in [false, true] {
        let t = team();
        let (task, job) = t.task(from_boss, 0);
        assert!(job.prompt.ends_with(&format!(
            "When you are done, answer once: reply_message(request_id={task}), or end your turn with the answer as your final message. If you send requests for it, answer after their replies arrive."
        )));
        let first = t.send(t.lead, "writer", "write it");
        let second = t.send(t.lead, "dev-core", "build it");
        let out = t.reply(t.lead, task).unwrap_err();
        let lines = [format!("- {first} to writer: queued"), format!("- {second} to dev-core: queued")];
        assert_eq!(out, refusal(task, &lines));
        assert!(t.open(task));
        assert!(t.rt.lock().requests[&task].reply.is_none());
        assert!(!t.log(t.lead).iter().any(|e| e.kind == LogKind::ReplyOut), "nothing was sent");
        assert!(t.rt.lock().nodes[&t.boss].inbox.is_empty());

        t.end(&job, 0);
        assert!(t.open(task), "no answer at the end of the turn either");
        let waiting = t.waiting_lines(t.lead);
        assert_eq!(waiting.len(), 1);
        assert_eq!(
            waiting[0].text,
            format!("req {task}: 답장 2개를 기다려요 ({first} writer, {second} dev-core) · 다 오면 이어서 답해요")
        );
        assert_eq!((waiting[0].req_id, waiting[0].turn_id), (Some(task), Some(job.turn_seq)));

        let jobs = t.tick(1);
        t.end(job_for(&jobs, t.writer), 1);
        t.end(job_for(&jobs, t.core), 1);
        let job = only(t.tick(2), t.lead);
        assert!(
            job.prompt.ends_with(&format!(
                "All replies for request {task} are in. Finish it: answer once, with reply_message(request_id={task}) or as your final message."
            )),
            "{}",
            job.prompt
        );
        assert_eq!(t.reply(t.lead, task).unwrap(), json!({ "ok": true }));
        t.end(&job, 2);
        let s = t.rt.lock();
        assert_eq!(s.requests[&task].status, RequestStatus::Answered);
        assert_eq!(s.requests[&task].reply.as_deref(), Some("the answer"));
        if from_boss {
            assert_eq!(s.nodes[&t.boss].inbox.len(), 1, "boss gets the answer");
        }
        drop(s);
        assert_eq!(t.waiting_lines(t.lead).len(), 1, "no line for a turn that waits for nothing");
        assert_eq!(t.late_lines(), 0);
    }
}

/// Test 4: `post_group` makes requests that hold the answer back; `notify` and FYIs don't.
#[test]
fn group_posts_hold_the_answer_back_and_notices_do_not() {
    let mut g = Graph::default();
    let gid = g.add_group(GroupKind::Vector, 3, Runtime::ClaudeCli, 0., 0.);
    let m = g.group(gid).unwrap().members.clone();
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    let names: Vec<String> = m.iter().map(|id| rt.lock().graph.node(*id).unwrap().name.clone()).collect();

    let now = crate::quota::now_secs();
    let task = rt.user_message(m[0], "the task".into()).unwrap().request_id;
    let job = start(&rt, now);
    rt.tool_notify(m[0], &names[1], "fyi", None).unwrap();
    rt.tool_post_group_fyi(m[0], "fyi to all", &[], None).unwrap();
    assert!(rt.tool_reply(m[0], task, "done").is_ok(), "notices are no requests");
    stream(&rt, &job, &success(Runtime::ClaudeCli), now);

    let task = rt.user_message(m[0], "another".into()).unwrap().request_id;
    let job = start(&rt, now + 1);
    let posted = rt.tool_post_group(m[0], "split it", &[]).unwrap();
    let ids: Vec<u64> = posted["sent"].as_array().unwrap().iter().map(|v| v["request_id"].as_u64().unwrap()).collect();
    let lines = [format!("- {} to {}: queued", ids[0], names[1]), format!("- {} to {}: queued", ids[1], names[2])];
    assert_eq!(rt.tool_reply(m[0], task, "done").unwrap_err(), refusal(task, &lines));
    stream(&rt, &job, &success(Runtime::ClaudeCli), now + 1);
    assert!(rt.lock().requests[&task].open);
}

/// Test 5: a request sent for it that closed with an error, a deadline or a cancel no longer
/// holds the answer back.
#[test]
fn errors_deadlines_and_cancels_let_the_answer_go() {
    // An error.
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    let writer = only(t.tick(1), t.writer);
    stream(&t.rt, &writer, &[super::resume_tests::failure(Runtime::ClaudeCli, "something broke")], t.now + 1);
    assert_eq!(t.rt.lock().requests[&part].status, RequestStatus::Error);
    let job = only(t.tick(2), t.lead);
    assert!(t.reply(t.lead, task).is_ok());
    t.end(&job, 2);

    // A deadline.
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    {
        let mut s = t.rt.lock();
        s.graph.limits.max_wait_min = Some(1);
        s.requests.get_mut(&task).unwrap().waited_ms = 120_000;
        assert!(super::scheduler::expire_wait_deadlines(&mut s, Instant::now()));
        assert!(!s.requests[&part].open);
    }
    let jobs = t.tick(1);
    let job = job_for(&jobs, t.lead);
    assert!(job.prompt.contains("[timeout]"), "{}", job.prompt);
    assert!(t.reply(t.lead, task).is_ok());
    t.end(job, 1);

    // A cancel, in the same turn.
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    assert!(t.reply(t.lead, task).is_err());
    t.rt.tool_cancel_request(t.lead, part, None, false).unwrap();
    assert!(t.reply(t.lead, task).is_ok());
    t.end(&job, 0);
    assert_eq!(t.late_lines(), 0);
}

/// Test 6: only the requests sent for it count, not the ones under them; but those hold back
/// the request they were sent for, which holds back this one.
#[test]
fn only_direct_requests_count_and_the_ones_under_them_hold_those_back() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let core = only(t.tick(1), t.core);
    let check = t.send(t.core, "tester", "check it");
    assert!(t.reply(t.core, part).is_err(), "dev-core waits for the tester");
    t.end(&core, 1);
    let line = format!("- {part} to dev-core: waiting for replies of its own");
    assert!(t.reply(t.lead, task).unwrap_err().contains(&line));

    // Saved by an older version: the part closed while the check under it is still open.
    t.rt.lock().deliver_reply(part, "built, not checked".into(), false);
    assert!(t.rt.lock().requests[&check].open);
    let jobs = t.tick(2);
    let job = job_for(&jobs, t.lead);
    assert!(t.reply(t.lead, task).is_ok(), "the check is not the lead's");
    t.end(job, 2);
}

/// Test 7: a saved count that is off is counted anew; a count of 0 with a request still open for
/// it neither lets `reply_message` answer nor the end of the turn.
#[test]
fn what_a_request_waits_for_is_counted_from_its_open_requests() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    for saved in [0, 5] {
        t.rt.lock().requests.get_mut(&task).unwrap().pending = saved;
        let again = restarted(&t.rt);
        assert_eq!(again.lock().requests[&task].pending, 1, "saved {saved}");
    }

    // Off by one in a running state: the same count decides both ways.
    t.rt.lock().requests.get_mut(&task).unwrap().pending = 1;
    let other = t.send(t.boss, "lead", "another task");
    let jobs = t.tick(1);
    let job = job_for(&jobs, t.lead);
    // The lead's turn on `other` sends for it, and the count says nothing is open.
    assert_eq!(t.rt.lock().nodes[&t.lead].active, Some(other));
    let more = t.send(t.lead, "tester", "test it");
    t.rt.lock().requests.get_mut(&other).unwrap().pending = 0;
    assert!(t.reply(t.lead, other).unwrap_err().contains(&format!("- {more} to tester: queued")));
    t.end(job, 1);
    let s = t.rt.lock();
    assert!(s.requests[&other].open, "the end of the turn doesn't answer it either");
    assert!(!s.requests[&other].finish_due, "nor does it get a turn to finish what still waits");
    assert!(!s.nodes[&t.lead].inbox.contains(&InboxItem::Request(other)));
    assert!(s.requests[&part].open);
}

/// Test 8: a reply that came in during the turn and wasn't read yet holds the answer back too.
#[test]
fn an_unread_reply_holds_the_answer_back() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    let writer = only(t.tick(1), t.writer);
    t.end(&writer, 1);
    assert_eq!(t.rt.lock().requests[&task].pending, 0);
    assert_eq!(
        t.reply(t.lead, task).unwrap_err(),
        format!(
            "Not sent: a reply for request {task} arrived that you haven't read yet ({part} from writer). End your turn to read it, then answer."
        )
    );
    t.end(&job, 1);
    assert!(t.open(task));
    assert!(t.waiting_lines(t.lead).is_empty(), "it waits for nothing: the reply is there");
    let job = only(t.tick(2), t.lead);
    assert!(t.reply(t.lead, task).is_ok());
    t.end(&job, 2);
}

/// Test 9: each request in the refusal says where it stands; a second refusal in the same turn is
/// short.
#[test]
fn the_refusal_says_where_each_request_stands() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let held = t.send(t.lead, "dev-core", "build it");
    let working = t.send(t.lead, "writer", "write it");
    let queued = t.send(t.lead, "tester", "test it");
    let own = t.send(t.lead, "dev-core", "and this");
    let reset_ms = (t.now + 3 * 3600) * 1000;
    {
        let mut s = t.rt.lock();
        // The writer works on its request.
        let n = s.nodes.get_mut(&t.writer).unwrap();
        n.current = n.inbox.pop_front();
        n.active = Some(working);
        n.status = Status::Running;
        // dev-core started `own` earlier and waits for the tester; now a limit holds it back.
        s.nodes.get_mut(&t.core).unwrap().inbox.retain(|item| *item != InboxItem::Request(own));
        s.requests.get_mut(&own).unwrap().started_ms = Some(0);
        s.new_request(Party::Node(t.core), t.tester, "check it".into(), Some(own));
    }
    t.blocks.record(CODEX, reset_ms, QuotaWindow::Weekly, "dev-ops", "graph-b", t.now * 1000);
    let lines = [
        format!("- {held} to dev-core: held by a usage limit until {}", super::limit_notice::clock(reset_ms)),
        format!("- {working} to writer: working on it now"),
        format!("- {queued} to tester: queued"),
        format!("- {own} to dev-core: waiting for replies of its own"),
    ];
    assert_eq!(t.reply(t.lead, task).unwrap_err(), refusal(task, &lines));
    assert_eq!(
        t.reply(t.lead, task).unwrap_err(),
        format!("Not sent: request {task} still waits for {held}, {working}, {queued}, {own}. End your turn.")
    );
    t.end(&job, 0);
    let line = format!("req {task}: 답장 4개를 기다려요 ({held} dev-core, {working} writer, {queued} tester 외 1개)");
    assert_eq!(t.waiting_lines(t.lead)[0].text, format!("{line} · 다 오면 이어서 답해요"));
}

/// Test 9: a limit whose reset isn't known has no time to tell: the request is queued.
#[test]
fn a_limit_without_a_known_reset_is_only_queued() {
    let t = team();
    let (task, _job) = t.task(true, 0);
    let held = t.send(t.lead, "dev-core", "build it");
    {
        let at_ms = (t.now + 3600) * 1000;
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&t.core).unwrap();
        n.status = Status::Error;
        n.failure_kind = Some(FailureKind::Quota);
        n.quota_retry_at_ms = Some(at_ms);
        n.quota_known = false;
        n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 3, at_ms });
        assert!(super::limit_notice::peer_limit(&s, t.core, t.now * 1000).is_some_and(|l| !l.known));
    }
    assert_eq!(t.reply(t.lead, task).unwrap_err(), refusal(task, &[format!("- {held} to dev-core: queued")]));
}

/// Test 10: the line at the end of each turn that still waits, with its request and turn.
#[test]
fn every_turn_that_still_waits_says_so() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let parts: Vec<u64> = ["dev-core", "writer", "tester"].into_iter().map(|to| t.send(t.lead, to, "part")).collect();
    let fourth = t.send(t.lead, "dev-core", "part");
    t.end(&job, 0);
    let first = &t.waiting_lines(t.lead)[0];
    assert_eq!(
        first.text,
        format!(
            "req {task}: 답장 4개를 기다려요 ({} dev-core, {} writer, {} tester 외 1개) · 다 오면 이어서 답해요",
            parts[0], parts[1], parts[2]
        )
    );
    assert_eq!((first.req_id, first.turn_id), (Some(task), Some(job.turn_seq)));

    let jobs = t.tick(1);
    t.end(job_for(&jobs, t.writer), 1);
    let job = only(t.tick(2), t.lead);
    assert!(job.prompt.ends_with(&format!(
        "Replies still pending for request {task}: 3 ({}, {}, {fourth}). You can't answer {task} until they arrive; do any other work, then end your turn.",
        parts[0], parts[2]
    )));
    t.end(&job, 2);
    let lines = t.waiting_lines(t.lead);
    assert_eq!(lines.len(), 2, "again, with what is left");
    assert_eq!(
        lines[1].text,
        format!(
            "req {task}: 답장 3개를 기다려요 ({} dev-core, {} tester, {fourth} dev-core) · 다 오면 이어서 답해요",
            parts[0], parts[2]
        )
    );
    assert_eq!(lines[1].turn_id, Some(job.turn_seq));
}

/// Test 18: a turn that answers at its end leaves no waiting line, and the answer (and a draft
/// flushed then) has the turn's id.
#[test]
fn the_closing_lines_of_a_turn_have_its_id() {
    let t = team();
    let (task, job) = t.task(true, 0);
    t.rt.lock().nodes.get_mut(&t.lead).unwrap().draft =
        Some(LogEntry { kind: LogKind::Assistant, text: "a draft".into(), ..Default::default() });
    let outcome = TurnOutcome { final_text: "done".into(), ..Default::default() };
    assert!(super::scheduler::finish_turn_locked_at(&mut t.rt.lock(), t.lead, job.turn_seq, outcome, t.now));
    assert_eq!(t.rt.lock().requests[&task].reply.as_deref(), Some("done"));
    let log = t.log(t.lead);
    let draft = log.iter().find(|e| e.kind == LogKind::Assistant && e.text == "a draft").unwrap();
    let answer = log.iter().find(|e| e.kind == LogKind::ReplyOut && e.req_id == Some(task)).unwrap();
    assert_eq!((draft.turn_id, answer.turn_id), (Some(job.turn_seq), Some(job.turn_seq)));
    assert!(t.waiting_lines(t.lead).is_empty(), "none for a turn that answers");
}

/// Test 11: the texts of spec 5.1.
#[test]
fn the_texts_say_to_answer_once_and_after_the_replies() {
    let t = team();
    let s = t.rt.lock();
    let system = s.system_text(s.graph.node(t.lead).unwrap());
    // The guide on asking comes between (ask-user spec 1.6).
    assert!(system.contains("\n- Answer each request once: with reply_message, or by ending your turn with the answer as your final message. Not both: after reply_message, end the turn without repeating the answer (one short line at most).\n- Your answer closes the request. If you need a decision"));
    assert!(system.contains("\n  - In your answer, say what the user decided.\n- You can't answer a request while requests you sent for it are still open: reply_message is refused and your final message is not sent. End your turn; their replies wake you, and you answer then. To answer without them, cancel_request them first (or cancel_request(id, stop_waiting=true) if the receiver is already working on it). Other requests you got are not held back by this: answer each when its own replies are in.\n"));
    assert!(!system.contains("Answer the request you are handling"));
    assert!(system.contains("\n- A request you send belongs to the request of this turn. If it is for another open request of yours, pass for_request=<id>.\n"));
    drop(s);

    // The finishing turn.
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    t.rt.tool_cancel_request(t.lead, part, None, false).unwrap();
    let job = only(t.tick(1), t.lead);
    assert!(job.prompt.ends_with(&format!(
        "Request {task} waits for nothing now (you cancelled {part}). Finish it: answer once with reply_message(request_id={task}) or end your turn with the answer as your final message."
    )));
    t.end(&job, 1);
}

/// Test 12: answering another request than the turn's goes by that one's open requests.
#[test]
fn answering_another_request_goes_by_its_own_requests() {
    let t = team();
    let (first, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
    let jobs = t.tick(1);
    let job = job_for(&jobs, t.lead);
    assert_eq!(t.rt.lock().nodes[&t.lead].active, Some(second));
    let out = t.reply(t.lead, first).unwrap_err();
    assert!(out.starts_with(&format!("Not sent: request {first} still waits")), "{out}");
    assert!(out.contains(&format!("- {part} to writer: working on it now")), "{out}");
    t.end(job, 1);
}

/// Test 13 (head's case): request 1 waits for its part; request 2 that came meanwhile is answered
/// right away, by `reply_message` or at the end of its turn; request 1 is answered after the part.
#[test]
fn another_request_is_answered_while_the_first_waits() {
    for explicit in [true, false] {
        let t = team();
        let (first, job) = t.task(true, 0);
        let part = t.send(t.lead, "writer", "write it");
        t.end(&job, 0);
        let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
        let jobs = t.tick(1);
        let lead = job_for(&jobs, t.lead);
        assert!(t.reply(t.lead, first).is_err(), "1 still waits for its part");
        if explicit {
            assert_eq!(t.reply(t.lead, second).unwrap(), json!({ "ok": true }));
        }
        t.end(lead, 1);
        let s = t.rt.lock();
        assert_eq!(s.requests[&second].status, RequestStatus::Answered, "explicit: {explicit}");
        assert!(s.requests[&first].open);
        drop(s);

        t.end(job_for(&jobs, t.writer), 2);
        assert!(!t.open(part));
        let job = only(t.tick(3), t.lead);
        assert!(t.reply(t.lead, first).is_ok());
        t.end(&job, 3);
        assert_eq!(t.late_lines(), 0);
    }
}

/// Test 16: `stop_waiting` lets go of a request someone works on: the parent waits for it no more,
/// and its reply is only logged.
#[test]
fn stop_waiting_lets_go_of_a_request_someone_works_on() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let core = only(t.tick(1), t.core);
    assert_eq!(
        t.rt.tool_cancel_request(t.lead, part, None, false).unwrap_err(),
        format!(
            "dev-core is working on it now. Wait for its reply, or ask the user to stop it. Or stop waiting for it with cancel_request({part}, stop_waiting=true)."
        )
    );
    assert_eq!(
        t.rt.tool_cancel_request(t.lead, part, None, true).unwrap(),
        json!({ "ok": true, "note": format!("You no longer wait for request {part}. dev-core keeps working; its reply will only be logged.") })
    );
    {
        let s = t.rt.lock();
        assert!(s.requests[&part].open, "it keeps working");
        assert_eq!(s.requests[&part].parent, Some(0));
        assert_eq!(s.requests[&task].pending, 0);
        // Nothing runs on the task now: it gets a turn to finish.
        assert!(s.requests[&task].finish_due);
        assert!(!s.nodes[&t.core].log.iter().any(|e| e.text.contains("거뒀어요")));
    }
    t.end(&core, 1);
    let late = format!("늦은 답장 (req {part}, dev-core) — 기다리지 않기로 한 요청이라 기록만 남겨요:\nfinished");
    assert!(t.log(t.lead).iter().any(|e| e.text == late));
    assert_eq!(t.rt.lock().nodes[&t.lead].inbox, vec![InboxItem::Request(task)], "only the finishing turn");
    let job = only(t.tick(2), t.lead);
    assert!(job.prompt.contains(&format!("Request {task} waits for nothing now")));
    t.end(&job, 2);
    assert_eq!(t.rt.lock().requests[&task].status, RequestStatus::Answered);
}

/// Test 16: let go of in the parent's own turn, the parent is answered in that turn; in another
/// request's turn, the parent gets a turn to finish.
#[test]
fn stop_waiting_in_the_parents_turn_or_another_ones() {
    // The parent's own turn: no finishing turn, it answers now.
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    let core = only(t.tick(1), t.core);
    t.rt.tool_cancel_request(t.lead, part, None, true).unwrap();
    assert!(!t.rt.lock().requests[&task].finish_due);
    assert!(t.reply(t.lead, task).is_ok());
    t.end(&job, 1);
    t.end(&core, 1);
    assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty());

    // Another request's turn: a finishing turn follows it.
    let t = team();
    let (first, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
    let jobs = t.tick(1);
    t.rt.tool_cancel_request(t.lead, part, None, true).unwrap();
    assert!(t.rt.lock().requests[&first].finish_due);
    t.end(job_for(&jobs, t.lead), 1);
    assert_eq!(t.rt.lock().requests[&second].status, RequestStatus::Answered);
    let job = only(t.tick(2), t.lead);
    assert!(job.prompt.contains(&format!("Request {first} waits for nothing now")));
    t.end(&job, 2);
    assert_eq!(t.rt.lock().requests[&first].status, RequestStatus::Answered);
    t.end(job_for(&jobs, t.core), 3);
    assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty(), "its reply doesn't wake the lead");
}

/// Test 16: someone working on a request under it is the same; nobody working makes it a cancel.
#[test]
fn stop_waiting_with_work_under_it_or_none_at_all() {
    let t = team();
    let (_, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let core = only(t.tick(1), t.core);
    let check = t.send(t.core, "tester", "check it");
    t.end(&core, 1);
    let tester = only(t.tick(2), t.tester);
    assert!(
        t.rt.tool_cancel_request(t.lead, part, None, false).unwrap_err().starts_with("tester is working on it now")
    );
    let out = t.rt.tool_cancel_request(t.lead, part, None, true).unwrap();
    assert!(out["note"].as_str().unwrap().starts_with("You no longer wait"), "{out}");
    let s = t.rt.lock();
    assert!(s.requests[&check].open && s.requests[&part].open);
    assert_eq!(s.requests[&check].parent, Some(part), "what is under it is left alone");
    drop(s);
    t.end(&tester, 2);

    // Nobody works on it: a cancel.
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    assert_eq!(
        t.rt.tool_cancel_request(t.lead, part, None, true).unwrap(),
        json!({ "ok": true, "note": "Cancelled. writer won't do it." })
    );
    assert_eq!(t.rt.lock().requests[&part].status, RequestStatus::Cancelled);
    assert_eq!(t.rt.lock().requests[&task].pending, 0);
}

/// Test 16: a reply for a parent closed by a deadline keeps the older text; only one let go of
/// says that nobody waits for it.
#[test]
fn a_reply_for_a_parent_that_ran_out_of_time_keeps_its_text() {
    let t = team();
    let (task, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let core = only(t.tick(1), t.core);
    t.rt.lock().deliver_reply(task, "[timeout] took too long".into(), true);
    t.end(&core, 1);
    let late = format!("늦은 답장 (req {part}, dev-core) — 원래 요청이 이미 끝나서 기록만 남겨요:\nfinished");
    assert!(t.log(t.lead).iter().any(|e| e.text == late));
    assert!(!t.log(t.lead).iter().any(|e| e.text.contains("기다리지 않기로")));
}

// Stage 2: `for_request` (spec 2.4).

fn send_for(t: &Team, to: &str, for_request: Option<u64>) -> Result<u64, String> {
    t.rt.tool_send_for(t.lead, to, "part", for_request, None).map(|out| out["request_id"].as_u64().unwrap())
}

/// Phone-screens spec 2.7, 1: the title is for the user; who gets the request reads only its words.
#[test]
fn the_receiver_is_not_told_the_title_of_a_request() {
    let t = team();
    t.rt.tool_send_for(t.boss, "lead", "build the page", None, Some("TITLE of the work")).unwrap();
    let job = only(t.tick(0), t.lead);
    assert!(job.prompt.contains("build the page") && !job.prompt.contains("TITLE"), "{}", job.prompt);
    assert!(t.log(t.lead).iter().chain(&t.log(t.boss)).all(|e| !e.text.contains("TITLE")));
}

/// Test 14: a request sent in request 2's turn belongs to 2, or to 1 with `for_request: 1`; then
/// 1 waits for it and 2 doesn't.
#[test]
fn for_request_puts_a_request_under_another_open_request() {
    // Without it: under the turn's request (and the same with the turn's own id).
    let t = team();
    let (first, job) = t.task(true, 0);
    t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
    let jobs = t.tick(1);
    let plain = send_for(&t, "tester", None).unwrap();
    let same = send_for(&t, "tester", Some(second)).unwrap();
    {
        let s = t.rt.lock();
        assert_eq!((s.requests[&plain].parent, s.requests[&same].parent), (Some(second), Some(second)));
        assert_eq!((s.requests[&first].pending, s.requests[&second].pending), (1, 2));
    }
    t.end(job_for(&jobs, t.lead), 1);
    assert!(t.open(second), "it waits for its own");

    // With it: under request 1, which waits for it; request 2 is answered.
    let t = team();
    let (first, job) = t.task(true, 0);
    t.send(t.lead, "writer", "write it");
    t.end(&job, 0);
    let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
    let jobs = t.tick(1);
    let more = send_for(&t, "dev-core", Some(first)).unwrap();
    {
        let s = t.rt.lock();
        assert_eq!(s.requests[&more].parent, Some(first));
        assert_eq!((s.requests[&first].pending, s.requests[&second].pending), (2, 0));
    }
    assert_eq!(t.reply(t.lead, second).unwrap(), json!({ "ok": true }));
    assert!(t.reply(t.lead, first).unwrap_err().contains(&format!("- {more} to dev-core: queued")));
    t.end(job_for(&jobs, t.lead), 1);
}

/// Test 15: `for_request` must be an open request to the sender that it has read; otherwise
/// nothing is sent.
#[test]
fn for_request_must_be_an_open_request_the_sender_has_read() {
    let t = team();
    let (done, job) = t.task(true, 0);
    assert!(t.reply(t.lead, done).is_ok());
    t.end(&job, 0);
    let others = t.send(t.lead, "writer", "the writer's");
    t.rt.user_message(t.lead, "the user's".into()).unwrap();
    let jobs = t.tick(1);
    let job = job_for(&jobs, t.lead);
    let unread = t.send(t.boss, "lead", "not read yet");
    let before = t.rt.lock().requests.len();
    for bad in [done, others, unread, 999] {
        assert_eq!(
            send_for(&t, "tester", Some(bad)).unwrap_err(),
            format!("for_request {bad} must be an open request sent to you that you have started")
        );
    }
    assert_eq!(t.rt.lock().requests.len(), before, "nothing was sent");
    assert!(t.rt.lock().nodes[&t.lead].inbox.contains(&InboxItem::Request(unread)), "still to read");
    t.end(job, 1);

    // The same for `post_group`.
    let mut g = Graph::default();
    let gid = g.add_group(GroupKind::Vector, 3, Runtime::ClaudeCli, 0., 0.);
    let m = g.group(gid).unwrap().members.clone();
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    let now = crate::quota::now_secs();
    let done = rt.user_message(m[0], "done".into()).unwrap().request_id;
    let job = start(&rt, now);
    stream(&rt, &job, &success(Runtime::ClaudeCli), now);
    let others = rt.user_message(m[1], "the other's".into()).unwrap().request_id;
    let unread = rt.user_message(m[0], "not read yet".into()).unwrap().request_id;
    let before = rt.lock().requests.len();
    for bad in [done, others, unread, 999] {
        assert_eq!(
            rt.tool_post_group_for(m[0], "split it", &[], Some(bad), None).unwrap_err(),
            format!("for_request {bad} must be an open request sent to you that you have started")
        );
    }
    assert_eq!(rt.lock().requests.len(), before, "nothing was sent");
}

/// Test 15a: put under a request that had a turn queued to finish it, the request is not handed
/// over again: the queued turn goes, and the new request's reply starts the turn that answers it.
#[test]
fn for_request_on_a_request_due_to_finish_takes_its_finishing_turn_back() {
    let t = team();
    let (first, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
    let jobs = t.tick(1);
    t.rt.tool_cancel_request(t.lead, part, None, true).unwrap();
    {
        let s = t.rt.lock();
        assert!(s.requests[&first].finish_due);
        assert!(s.nodes[&t.lead].inbox.contains(&InboxItem::Request(first)));
    }
    let more = send_for(&t, "writer", Some(first)).unwrap();
    {
        let s = t.rt.lock();
        assert!(!s.requests[&first].finish_due);
        assert!(!s.nodes[&t.lead].inbox.contains(&InboxItem::Request(first)), "the finishing turn went");
        assert_eq!(s.requests[&first].pending, 1);
    }
    t.end(job_for(&jobs, t.lead), 1);
    assert_eq!(t.rt.lock().requests[&second].status, RequestStatus::Answered);

    let writer = only(t.tick(2), t.writer);
    assert_eq!(t.rt.lock().nodes[&t.lead].status, Status::Waiting, "no turn hands request 1 over again");
    t.end(&writer, 2);
    let job = only(t.tick(3), t.lead);
    assert!(job.prompt.contains(&format!("[reply to your request {more}, from writer")), "{}", job.prompt);
    assert!(job.prompt.contains(&format!("All replies for request {first} are in.")), "{}", job.prompt);
    assert!(t.reply(t.lead, first).is_ok());
    t.end(&job, 3);
    let read = t.log(t.lead).iter().filter(|e| e.kind == LogKind::RequestIn && e.req_id == Some(first)).count();
    assert_eq!(read, 1, "request 1 was handed over once");
    t.end(job_for(&jobs, t.core), 4);
}

/// The log line of a tool call names the request a request is for, and a `cancel_request` that
/// only stops waiting.
#[test]
fn tool_lines_show_for_request_and_stop_waiting() {
    let brief = super::cli::tool_brief;
    let send = json!({ "target": "writer", "content": "write it", "for_request": 12 });
    assert_eq!(brief("mcp__graph__send_message", &send), "→ writer: write it → req 12");
    let send = json!({ "target": "writer", "content": "write it", "for_request": "12" });
    assert_eq!(brief("mcp__graph__send_message", &send), "→ writer: write it → req 12");
    assert_eq!(brief("mcp__graph__send_message", &json!({ "target": "writer", "content": "x" })), "→ writer: x");
    let post = brief("mcp__graph__post_group", &json!({ "content": "split it", "for_request": 7 }));
    assert!(post.starts_with("post_group(") && post.ends_with(" → req 7"), "{post}");
    let stop = json!({ "request_id": 41, "stop_waiting": true });
    assert_eq!(brief("mcp__graph__cancel_request", &stop), "✕ req 41 (기다리지 않기)");
    let stop = json!({ "request_id": 41, "stop_waiting": true, "reason": "too slow" });
    assert_eq!(brief("mcp__graph__cancel_request", &stop), "✕ req 41 (기다리지 않기): too slow");
    assert_eq!(brief("mcp__graph__cancel_request", &json!({ "request_id": 41, "stop_waiting": false })), "✕ req 41");
}

/// The request named by the first line of `node`'s log of `kind` for request `req`.
fn turn_req_of(t: &Team, node: u64, kind: LogKind, req: u64) -> Option<u64> {
    t.log(node).into_iter().find(|e| e.kind == kind && e.req_id == Some(req)).expect("the line").turn_req
}

/// Ends `job` on a Claude turn that writes `text` last.
fn end_with_text(t: &Team, job: &TurnJob, text: &str, secs: i64) {
    let events = [
        json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}}),
        json!({"type":"result","is_error":false,"result":text}),
    ];
    stream(&t.rt, job, &events, t.now + secs);
}

/// Test 18a (stage 3): the lines that open and end a turn name the request it works on (5.2's
/// table), and its logs fold as the app and the web console will show them.
#[test]
fn the_lines_of_a_turn_name_its_request() {
    use super::{FoldKind, FoldMark, fold_marks};
    for from_boss in [true, false] {
        let t = team();
        let (task, job) = t.task(from_boss, 0);
        if from_boss {
            assert_eq!(turn_req_of(&t, t.lead, LogKind::RequestIn, task), Some(task), "a request's turn");
        }
        let part = t.send(t.lead, "writer", "write it");
        t.end(&job, 0);
        assert_eq!(t.waiting_lines(t.lead)[0].turn_req, Some(task), "the line of a turn that waits");
        // A user's message that waited for nothing keeps its line from before the turn: the
        // turn's first line names the request then.
        let log = t.log(t.lead);
        let first = log.iter().find(|e| e.turn_id == Some(job.turn_seq)).unwrap();
        assert_eq!(first.turn_req, Some(task), "{log:?}");

        // The turn of the reply: answered with reply_message, then a last text.
        let writer = only(t.tick(1), t.writer);
        t.rt.tool_reply(t.writer, part, "written").unwrap();
        t.end(&writer, 1);
        let job = only(t.tick(2), t.lead);
        assert_eq!(turn_req_of(&t, t.lead, LogKind::ReplyIn, part), Some(task), "a turn of replies");
        t.reply(t.lead, task).unwrap();
        end_with_text(&t, &job, "정리했어요", 2);
        let log = t.log(t.lead);
        let answer = log.iter().find(|e| e.kind == LogKind::ReplyOut && e.req_id == Some(task)).unwrap();
        let last = log.iter().rfind(|e| e.kind == LogKind::Assistant).unwrap();
        assert_eq!((last.text.as_str(), last.turn_id), ("정리했어요", Some(job.turn_seq)));
        assert_eq!(fold_marks(&log, None), [FoldMark { seq: last.seq, into: answer.seq, kind: FoldKind::Closing }]);
        assert!(fold_marks(&log, Some(job.turn_seq)).is_empty(), "not while the turn runs");
    }

    // The end of a turn: the answer sent from its last text, after the summary line.
    let t = team();
    let (task, job) = t.task(true, 0);
    end_with_text(&t, &job, "the answer", 0);
    let log = t.log(t.lead);
    let answer = log.iter().find(|e| e.kind == LogKind::ReplyOut && e.req_id == Some(task)).unwrap();
    assert_eq!(answer.turn_req, Some(task));
    let text = log.iter().find(|e| e.kind == LogKind::Assistant).unwrap();
    assert_eq!(fold_marks(&log, None), [FoldMark { seq: answer.seq, into: text.seq, kind: FoldKind::Delivered }]);

    // A turn finishing a request that waits for nothing any more.
    let t = team();
    let (first, job) = t.task(true, 0);
    let part = t.send(t.lead, "dev-core", "build it");
    t.end(&job, 0);
    let second = t.rt.user_message(t.lead, "second".into()).unwrap().request_id;
    let jobs = t.tick(1);
    t.rt.tool_cancel_request(t.lead, part, None, true).unwrap();
    t.end(job_for(&jobs, t.lead), 1);
    assert_eq!(turn_req_of(&t, t.lead, LogKind::ReplyOut, second), Some(second), "the end of another request's turn");
    let job = only(t.tick(2), t.lead);
    let finishing = t.log(t.lead).into_iter().rfind(|e| e.kind == LogKind::System && e.req_id == Some(first)).unwrap();
    assert!(finishing.text.contains("마무리하는 턴"));
    assert_eq!(finishing.turn_req, Some(first), "a finishing turn");
    t.end(&job, 2);
    assert_eq!(turn_req_of(&t, t.lead, LogKind::ReplyOut, first), Some(first));

    // Replies to requests sent outside any request: their turn works on none.
    let t = team();
    let part = t.send(t.lead, "writer", "write it");
    let writer = only(t.tick(0), t.writer);
    t.rt.tool_reply(t.writer, part, "written").unwrap();
    t.end(&writer, 0);
    let job = only(t.tick(1), t.lead);
    end_with_text(&t, &job, "noted", 1);
    let log = t.log(t.lead);
    assert!(log.iter().all(|e| e.turn_req.is_none()), "{log:?}");
    assert!(fold_marks(&log, None).is_empty());
}
