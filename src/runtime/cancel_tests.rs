//! `cancel_request` (quota-routing spec 3; §11 stage 1, item 10). There is no `ask` and no
//! request to another graph (`out`) yet, so their refusals are not here.

use std::sync::Arc;

use serde_json::json;

use super::health::FailureKind;
use super::resume_tests::{failure, restarted, start, stream, success};
use super::scheduler::TurnJob;
use super::{AgentRuntime, BlockKey, InboxItem, RequestStatus, RetryState, RuntimeBlocks, Status};
use crate::model::{Graph, Runtime};
use crate::quota::{AccountQuota, QuotaScope, QuotaWindow};

const CODEX_LIMIT: &str = "You've hit your usage limit.";
/// Longer than the 60 minutes that make a limit long: the senders get status notices.
const LONG_MS: i64 = (2 * 86_400 + 9 * 3_600) * 1000;
const CODEX: BlockKey = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };

/// lead (Claude) sends to dev-core (Codex) and writer (Claude); dev-core sends to tester (Claude);
/// writer sends to dev-core and tester.
struct Team {
    blocks: Arc<RuntimeBlocks>,
    rt: AgentRuntime,
    lead: u64,
    core: u64,
    tester: u64,
    writer: u64,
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
    team_with(|_, _| {})
}

/// [`team`], with `change` made to its graph (given the lead's id).
fn team_with(change: impl FnOnce(&mut Graph, u64)) -> Team {
    let mut g = Graph::default();
    let lead = agent(&mut g, "lead", Runtime::ClaudeCli);
    let core = agent(&mut g, "dev-core", Runtime::CodexCli);
    let tester = agent(&mut g, "tester", Runtime::ClaudeCli);
    let writer = agent(&mut g, "writer", Runtime::ClaudeCli);
    for (from, to) in [(lead, core), (lead, writer), (core, tester), (writer, core), (writer, tester)] {
        g.add_edge(from, to).unwrap();
    }
    change(&mut g, lead);
    let blocks = Arc::<RuntimeBlocks>::default();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "graph-a");
    rt.sync_graph(&g);
    Team { blocks, rt, lead, core, tester, writer, now: crate::quota::now_secs() }
}

fn only(jobs: Vec<TurnJob>, node: u64) -> TurnJob {
    assert_eq!(jobs.iter().map(|j| j.node.id).collect::<Vec<_>>(), vec![node]);
    jobs.into_iter().next().unwrap()
}

impl Team {
    fn tick(&self, secs: i64) -> Vec<TurnJob> {
        self.rt.collect_tick_at(self.now + secs)
    }

    fn send(&self, from: u64, to: &str, content: &str) -> u64 {
        self.rt.tool_send(from, to, content).unwrap()["request_id"].as_u64().unwrap()
    }

    /// The lead takes the user's task (request 30 in the spec) in a turn that sends one part to
    /// dev-core (41). The turn ends; the task waits for the part.
    fn lead_sends(&self) -> (u64, u64) {
        let task = self.rt.user_message(self.lead, "the task".into()).unwrap().request_id;
        let job = start(&self.rt, self.now);
        let part = self.send(self.lead, "dev-core", "the part");
        stream(&self.rt, &job, &success(Runtime::ClaudeCli), self.now);
        (task, part)
    }

    /// dev-core starts the part and asks the tester (42); its turn ends waiting for the answer.
    fn core_asks_tester(&self, secs: i64) -> u64 {
        let job = only(self.tick(secs), self.core);
        let check = self.send(self.core, "tester", "check it");
        stream(&self.rt, &job, &success(Runtime::CodexCli), self.now + secs);
        check
    }

    fn cancel(&self, request: u64, reason: Option<&str>) -> Result<serde_json::Value, String> {
        self.rt.tool_cancel_request(self.lead, request, reason, false)
    }

    fn log_has(&self, node: u64, text: &str) -> bool {
        self.rt.lock().nodes[&node].log.iter().any(|e| e.text == text)
    }
}

/// Puts `node` in a quota wait that doesn't know its reset, begun 31 minutes ago: long enough for
/// the senders of what it holds to get status notices.
fn backoff_wait(t: &Team, node: u64) {
    let at_ms = (t.now + 3600) * 1000;
    let mut s = t.rt.lock();
    let n = s.nodes.get_mut(&node).unwrap();
    n.status = Status::Error;
    n.failure_kind = Some(FailureKind::Quota);
    n.quota_retry_at_ms = Some(at_ms);
    n.quota_retries = 3;
    n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 3, at_ms });
    n.quota_since_ms = Some((t.now - 31 * 60) * 1000);
}

/// Whether `node` waits for nothing: no retry, no limit, no error.
fn waits_for_nothing(t: &Team, node: u64) -> bool {
    let s = t.rt.lock();
    let n = &s.nodes[&node];
    n.status == Status::Idle
        && n.retry.is_none()
        && n.quota_retry_at_ms.is_none()
        && n.quota_retries == 0
        && n.net_retries == 0
        && n.failure_kind.is_none()
        && !n.held_by_block
        && !n.quota_known
        && n.quota_since_ms.is_none()
}

#[test]
fn every_agent_has_the_tool_and_its_log_line_names_the_request() {
    let t = team();
    for node in [t.lead, t.core, t.tester, t.writer] {
        assert!(t.rt.tools_for(node).contains(&"cancel_request"));
    }
    // Claude's allowlist, Codex's approvals and Antigravity's permissions all come from this.
    assert!(super::cli::OUR_TOOLS.contains(&"cancel_request"));
    let brief = super::cli::tool_brief;
    assert_eq!(brief("mcp__graph__cancel_request", &json!({ "request_id": 41 })), "✕ req 41");
    assert_eq!(
        brief("mcp__graph__cancel_request", &json!({ "request_id": 41, "reason": "writer does it" })),
        "✕ req 41: writer does it"
    );
}

#[test]
fn refuses_what_is_not_the_callers_or_not_open_or_being_worked_on() {
    let t = team();
    assert_eq!(t.cancel(999, None).unwrap_err(), "unknown request 999");
    let done = t.send(t.lead, "writer", "write it");
    let job = only(t.tick(1), t.writer);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 1);
    assert_eq!(t.cancel(done, None).unwrap_err(), format!("request {done} is already answered or closed"));

    let users = t.rt.user_message(t.core, "the user's own".into()).unwrap().request_id;
    let writers = t.send(t.writer, "dev-core", "the writer's");
    for request in [users, writers] {
        assert_eq!(t.cancel(request, None).unwrap_err(), format!("request {request} was not sent by you"));
        assert!(t.rt.lock().requests[&request].open);
    }
    assert_eq!(t.rt.lock().nodes[&t.core].inbox.len(), 2, "nothing was taken out");
}

#[test]
fn refuses_a_request_that_an_agent_is_running_or_one_under_it() {
    let t = team();
    let (_, part) = t.lead_sends();
    let job = only(t.tick(1), t.core);
    let refused = format!(
        "dev-core is working on it now. Wait for its reply, or ask the user to stop it. Or stop waiting for it with cancel_request({part}, stop_waiting=true)."
    );
    assert_eq!(t.cancel(part, None).unwrap_err(), refused);
    let check = t.send(t.core, "tester", "check it");
    stream(&t.rt, &job, &success(Runtime::CodexCli), t.now + 1);

    let tester = only(t.tick(2), t.tester);
    let refused = format!(
        "tester is working on it now. Wait for its reply, or ask the user to stop it. Or stop waiting for it with cancel_request({part}, stop_waiting=true)."
    );
    assert_eq!(t.cancel(part, Some("too slow")).unwrap_err(), refused, "the request under it is running");
    let s = t.rt.lock();
    assert!(s.requests[&part].open && s.requests[&check].open);
    assert_eq!(s.nodes[&t.tester].status, Status::Running);
    assert!(!s.nodes[&t.tester].log.iter().any(|e| e.text.contains("거뒀어요")));
    drop(s);
    stream(&t.rt, &tester, &success(Runtime::ClaudeCli), t.now + 2);
}

#[test]
fn a_waiting_request_closes_and_leaves_the_receivers_queue() {
    let t = team();
    let (task, part) = t.lead_sends();
    let other = t.send(t.writer, "dev-core", "the writer's");
    let out = t.cancel(part, None).unwrap();
    assert_eq!(out, json!({ "ok": true, "note": "Cancelled. dev-core won't do it." }));
    {
        let s = t.rt.lock();
        let req = &s.requests[&part];
        assert!(!req.open);
        assert_eq!(req.status, RequestStatus::Cancelled);
        assert!(req.finished_ms.is_some());
        assert_eq!(s.nodes[&t.core].inbox, [InboxItem::Request(other)], "only the cancelled one left");
        assert_eq!(s.requests[&task].pending, 0);
        // No reply turn for the one who took it back: a turn to finish its task, which waits for
        // nothing now.
        assert_eq!(s.nodes[&t.lead].inbox, [InboxItem::Request(task)]);
        assert!(s.requests[&task].finish_due);
    }
    assert!(t.log_has(t.core, &format!("요청 #{part}을 lead가 거뒀어요")));
    assert_eq!(t.cancel(part, None).unwrap_err(), format!("request {part} is already answered or closed"));
    let jobs = t.tick(1);
    let job = jobs.iter().find(|j| j.node.id == t.core).expect("dev-core's turn");
    assert!(job.prompt.contains(&format!("[request {other} from writer")));
    let lead = jobs.iter().find(|j| j.node.id == t.lead).expect("the lead finishes its task");
    assert!(lead.prompt.contains(&format!("Request {task} waits for nothing now (you cancelled {part})")));
}

#[test]
fn a_limit_wait_drops_the_cancelled_work_even_when_a_reply_to_it_is_first() {
    for other_work in [false, true] {
        let t = team();
        let (_, part) = t.lead_sends();
        let check = t.core_asks_tester(1);
        let job = only(t.tick(2), t.tester);
        stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
        let job = only(t.tick(3), t.core);
        crate::quota::with_test_codex_quota(AccountQuota::default(), || {
            stream(&t.rt, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], t.now + 3)
        });
        let later = other_work.then(|| t.send(t.writer, "dev-core", "the writer's"));
        {
            let s = t.rt.lock();
            let n = &s.nodes[&t.core];
            assert!(matches!(n.inbox.front(), Some(InboxItem::Reply { child, .. }) if *child == check));
            assert!(n.resumed && n.status == Status::Error && n.retry.is_some());
        }

        t.cancel(part, Some("writer does it")).unwrap();
        let s = t.rt.lock();
        let n = &s.nodes[&t.core];
        assert!(!n.resumed, "the next item is not what the failed turn was doing (other work {other_work})");
        match later {
            Some(later) => {
                assert_eq!(n.inbox, [InboxItem::Request(later)]);
                assert_eq!(n.status, Status::Error, "the limit still holds the other work back");
                assert!(n.retry.is_some_and(|r| r.kind == FailureKind::Quota) && n.quota_retry_at_ms.is_some());
                assert_eq!(n.quota_retries, 1);
            }
            None => {
                assert!(n.inbox.is_empty());
                drop(s);
                assert!(waits_for_nothing(&t, t.core), "nothing left to wait for");
            }
        }
    }
}

#[test]
fn a_request_held_by_a_block_is_dropped_and_its_agent_stops_waiting() {
    let t = team();
    let (_, part) = t.lead_sends();
    t.blocks.record(CODEX, t.now * 1000 + LONG_MS, QuotaWindow::Weekly, "dev-ops", "graph-b", t.now * 1000);
    assert!(t.tick(1).is_empty());
    assert!(t.rt.lock().nodes[&t.core].held_by_block);
    // A probe that has not started its turn yet.
    {
        let mut s = t.rt.lock();
        let me = s.blocks.me(t.core);
        assert!(t.blocks.try_probe(CODEX, &me));
        s.nodes.get_mut(&t.core).unwrap().probe = Some(CODEX);
    }
    t.cancel(part, None).unwrap();
    assert!(waits_for_nothing(&t, t.core));
    assert!(t.rt.lock().nodes[&t.core].inbox.is_empty());
    assert!(t.rt.lock().nodes[&t.core].probe.is_none());
    assert_eq!(t.blocks.list()[0].probing, None, "another agent may test the block");
    assert_eq!(t.blocks.list().len(), 1, "the block itself stays");
}

#[test]
fn cancelling_a_request_that_waits_on_another_cleans_up_below_it() {
    for other_work in [false, true] {
        let t = team();
        let (_, part) = t.lead_sends();
        let check = t.core_asks_tester(1);
        let later = other_work.then(|| t.send(t.writer, "tester", "the writer's"));
        backoff_wait(&t, t.tester);
        assert!(t.tick(2).is_empty());
        let has_notice =
            t.rt.lock().nodes[&t.core].inbox.iter().any(|i| i.is_notice() && i.reply_child() == Some(check));
        assert!(has_notice, "dev-core heard that the tester is held back");

        t.cancel(part, None).unwrap();
        let s = t.rt.lock();
        assert_eq!(s.requests[&part].status, RequestStatus::Cancelled);
        assert_eq!(s.requests[&check].status, RequestStatus::Interrupted);
        assert!(!s.requests[&check].open);
        assert!(s.nodes[&t.core].inbox.is_empty(), "the status notice about the work below went too");
        let n = &s.nodes[&t.tester];
        match later {
            Some(later) => {
                assert_eq!(n.inbox, [InboxItem::Request(later)]);
                assert_eq!(n.status, Status::Error, "other work keeps its limit wait");
                assert!(n.retry.is_some() && n.quota_retry_at_ms.is_some() && n.quota_since_ms.is_some());
                assert_eq!(n.quota_retries, 3);
                drop(s);
            }
            None => {
                assert!(n.inbox.is_empty());
                drop(s);
                assert!(waits_for_nothing(&t, t.tester));
            }
        }
        assert!(t.log_has(t.tester, &format!("요청 #{check}을 lead가 거뒀어요")));
        assert!(t.log_has(t.core, &format!("요청 #{part}을 lead가 거뒀어요")));
        assert_eq!(t.rt.lock().nodes[&t.core].status, Status::Idle, "dev-core waits for no reply any more");
    }
}

#[test]
fn a_block_wait_elsewhere_survives_when_the_agent_has_other_work() {
    let t = team();
    let (_, part) = t.lead_sends();
    let other = t.send(t.writer, "dev-core", "the writer's");
    t.blocks.record(CODEX, t.now * 1000 + LONG_MS, QuotaWindow::Weekly, "dev-ops", "graph-b", t.now * 1000);
    t.tick(1);
    t.cancel(part, None).unwrap();
    let s = t.rt.lock();
    let n = &s.nodes[&t.core];
    assert_eq!(n.inbox, [InboxItem::Request(other)]);
    assert!(n.held_by_block && n.status == Status::Error && n.retry.is_some());
}

#[test]
fn the_parent_waits_for_one_less_and_closes_at_the_end_of_the_turn() {
    let t = team();
    let (task, part) = t.lead_sends();
    t.blocks.record(CODEX, t.now * 1000 + LONG_MS, QuotaWindow::Weekly, "dev-ops", "graph-b", t.now * 1000);
    assert!(t.tick(1).is_empty());
    let job = only(t.tick(2), t.lead);
    assert!(job.prompt.contains(&format!("cancel_request({part})")));
    t.cancel(part, Some("I'll do it myself")).unwrap();
    assert_eq!(t.rt.lock().requests[&task].pending, 0);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    let s = t.rt.lock();
    assert_eq!(s.requests[&task].status, RequestStatus::Answered);
    assert_eq!(s.requests[&task].reply.as_deref(), Some("finished"));
    assert!(s.nodes[&t.lead].inbox.is_empty());
    drop(s);
    assert!(waits_for_nothing(&t, t.core));
    for secs in [3, 60, 3600] {
        assert!(t.tick(secs).is_empty());
    }
}

/// The lead takes the part back in a turn on other work, while the status notice about the part
/// waits in its inbox: the notice is old news, and the task gets a turn of its own that answers it.
#[test]
fn a_parent_whose_agent_is_busy_elsewhere_gets_its_own_turn() {
    let t = team();
    let (task, part) = t.lead_sends();
    t.blocks.record(CODEX, t.now * 1000 + LONG_MS, QuotaWindow::Weekly, "dev-ops", "graph-b", t.now * 1000);
    let other = t.rt.user_message(t.lead, "something else".into()).unwrap().request_id;
    let job = only(t.tick(1), t.lead);
    assert!(job.prompt.contains(&format!("[request {other} from")));
    let has_notice = t.rt.lock().nodes[&t.lead].inbox.iter().any(|i| i.is_notice() && i.reply_child() == Some(part));
    assert!(has_notice, "the lead heard that dev-core is held back");

    t.cancel(part, None).unwrap();
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 1);
    {
        let s = t.rt.lock();
        assert_eq!(s.requests[&other].status, RequestStatus::Answered);
        assert!(s.requests[&task].open && s.requests[&task].pending == 0);
    }
    let job = only(t.tick(2), t.lead);
    assert!(!job.prompt.contains("[status of"), "{}", job.prompt);
    assert!(
        job.prompt.contains(&format!("Request {task} waits for nothing now (you cancelled {part}). Finish it")),
        "{}",
        job.prompt
    );
    assert!(!job.prompt.contains(&format!("[request {task} from")), "not the task again: {}", job.prompt);
    let dropped = format!("지난 상태 알림 (req {part}, dev-core)");
    assert!(t.rt.lock().nodes[&t.lead].log.iter().any(|e| e.text.starts_with(&dropped)));
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    let s = t.rt.lock();
    assert_eq!(s.requests[&task].status, RequestStatus::Answered);
    assert!(s.nodes[&t.lead].inbox.is_empty());
    drop(s);
    assert!(t.tick(3).is_empty());
}

/// The lead takes the part back in its status turn, and that turn then fails on the network: the
/// retry finds only the old notice. The task, waiting for nothing, still gets a turn to finish it,
/// one that doesn't hand over the task again as if it were new.
#[test]
fn a_parent_left_waiting_for_nothing_by_a_failed_turn_gets_a_short_turn_to_finish_it() {
    let t = team_with(|g, lead| {
        let boss = agent(g, "boss", Runtime::ClaudeCli);
        g.add_edge(boss, lead).unwrap();
    });
    let boss = t.rt.lock().graph.resolve("boss").unwrap().id;
    let task = t.send(boss, "lead", "the task");
    let job = only(t.tick(0), t.lead);
    let part = t.send(t.lead, "dev-core", "the part");
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    t.blocks.record(CODEX, t.now * 1000 + LONG_MS, QuotaWindow::Weekly, "dev-ops", "graph-b", t.now * 1000);
    assert!(t.tick(1).is_empty());
    let job = only(t.tick(2), t.lead);
    assert!(job.prompt.contains("[status of your request"));
    t.cancel(part, Some("I'll do it myself")).unwrap();
    stream(&t.rt, &job, &[failure(Runtime::ClaudeCli, "connection reset by peer")], t.now + 2);

    let jobs: Vec<TurnJob> = [3, 60, 600, 1800, 3600, 5400, 7200].into_iter().flat_map(|secs| t.tick(secs)).collect();
    let job = only(jobs, t.lead);
    assert!(
        job.prompt.ends_with(&format!(
            "Request {task} waits for nothing now (you cancelled {part}). Finish it: answer once with reply_message(request_id={task}) or end your turn with the answer as your final message."
        )),
        "{}",
        job.prompt
    );
    assert!(!job.prompt.contains("the task"), "not the request again: {}", job.prompt);
    let received = format!("← boss (req {task}): the task");
    assert_eq!(t.rt.lock().nodes[&t.lead].log.iter().filter(|e| e.text == received).count(), 1, "logged once");
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 7200);
    let s = t.rt.lock();
    assert_eq!(s.requests[&task].status, RequestStatus::Answered);
    assert!(s.nodes[&t.lead].inbox.is_empty());
    drop(s);
    let reply = only(t.tick(7300), boss);
    assert!(reply.prompt.contains(&format!("[reply to your request {task}, from lead")), "{}", reply.prompt);
}

#[test]
fn an_error_that_is_no_retry_stays() {
    let t = team();
    let (_, part) = t.lead_sends();
    {
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&t.core).unwrap();
        n.status = Status::Error;
        n.failure_kind = Some(FailureKind::Other);
    }
    t.cancel(part, None).unwrap();
    let s = t.rt.lock();
    assert!(s.nodes[&t.core].inbox.is_empty());
    assert_eq!(s.nodes[&t.core].status, Status::Error);
    assert_eq!(s.nodes[&t.core].failure_kind, Some(FailureKind::Other));
}

#[test]
fn a_network_retry_for_cancelled_work_ends_too() {
    let t = team();
    let (_, part) = t.lead_sends();
    {
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&t.core).unwrap();
        let at_ms = (t.now + 60) * 1000;
        n.status = Status::Error;
        n.failure_kind = Some(FailureKind::Network);
        n.retry = Some(RetryState { kind: FailureKind::Network, attempt: 2, at_ms });
        n.net_retries = 2;
    }
    t.cancel(part, None).unwrap();
    assert!(waits_for_nothing(&t, t.core));
}

#[test]
fn the_receiver_logs_the_reason_and_hears_of_it_once_before_its_next_turn() {
    let t = team();
    // Sent outside a turn: no parent, so nothing else is left open after the restart.
    let part = t.send(t.lead, "dev-core", "the part");
    let long = "x".repeat(600);
    t.cancel(part, Some(&format!("  {long}  "))).unwrap();
    assert!(t.log_has(t.core, &format!("요청 #{part}을 lead가 거뒀어요: {}", "x".repeat(500))));
    let note = format!("Request {part} was cancelled by lead; don't continue it.");
    assert!(t.tick(1).is_empty(), "the note starts no turn");

    // It waits for the next turn, over a restart too.
    let again = restarted(&t.rt);
    let next = again.tool_send(t.lead, "dev-core", "something else").unwrap()["request_id"].as_u64().unwrap();
    let job = only(again.collect_tick_at(t.now + 2), t.core);
    assert!(job.prompt.contains(&note), "{}", job.prompt);
    assert!(job.prompt.contains(&format!("[request {next} from lead")));
    stream(&again, &job, &success(Runtime::CodexCli), t.now + 2);
    again.tool_send(t.lead, "dev-core", "and more").unwrap();
    // dev-core's next turn does not hear it again.
    let jobs = again.collect_tick_at(t.now + 3);
    let job = jobs.iter().find(|j| j.node.id == t.core).expect("dev-core's next turn");
    assert!(!job.prompt.contains(&note), "once");
}

#[test]
fn a_blank_reason_is_no_reason() {
    let t = team();
    let (_, part) = t.lead_sends();
    t.cancel(part, Some("   ")).unwrap();
    assert!(t.log_has(t.core, &format!("요청 #{part}을 lead가 거뒀어요")));
}
