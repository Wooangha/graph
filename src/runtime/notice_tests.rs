//! What agents are told about usage limits (quota-routing spec 2.1–2.3 and 4; §11 stage 1, items
//! 5–8). The `ask` bullets of item 7 are left out: there is no `ask` yet.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::TimeZone;
use serde_json::json;

use super::health::FailureKind;
use super::resume_tests::{failure, start, stream, success};
use super::scheduler::TurnJob;
use super::{AgentRuntime, BlockKey, InboxItem, Party, RequestStatus, RetryState, RuntimeBlocks, Status};
use crate::model::{Graph, GroupKind, Runtime};
use crate::quota::{AccountQuota, LimitWindow, QuotaScope, QuotaWindow, window_label};

const CODEX_LIMIT: &str = "You've hit your usage limit.";
/// A long limit: 2 days 9 hours, and a little more so it reads the same for the seconds a test takes.
const LONG_MS: i64 = (2 * 86_400 + 9 * 3_600 + 30) * 1000;
const CODEX: BlockKey = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };

/// lead (Claude) can send to dev-core (Codex) and writer (Claude). All in graph "graph-a".
struct Team {
    blocks: Arc<RuntimeBlocks>,
    rt: AgentRuntime,
    lead: u64,
    core: u64,
    writer: u64,
    /// Unix seconds when the test began (the real time: turns record real start times).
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

fn team_with(change: impl FnOnce(&mut Graph, u64)) -> Team {
    let mut g = Graph::default();
    let lead = agent(&mut g, "lead", Runtime::ClaudeCli);
    let core = agent(&mut g, "dev-core", Runtime::CodexCli);
    let writer = agent(&mut g, "writer", Runtime::ClaudeCli);
    g.add_edge(lead, core).unwrap();
    g.add_edge(lead, writer).unwrap();
    change(&mut g, lead);
    let blocks = Arc::<RuntimeBlocks>::default();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "graph-a");
    rt.sync_graph(&g);
    Team { blocks, rt, lead, core, writer, now: crate::quota::now_secs() }
}

fn team() -> Team {
    team_with(|_, _| {})
}

impl Team {
    fn ms(&self, secs: i64) -> i64 {
        (self.now + secs) * 1000
    }

    /// Another graph's agent hit the weekly Codex limit `secs` into the test; it resets `reset_ms`.
    fn block_codex(&self, reset_ms: i64, secs: i64) {
        self.blocks.record(CODEX, reset_ms, QuotaWindow::Weekly, "dev-ops", "graph-b", self.ms(secs));
    }

    fn tick(&self, secs: i64) -> Vec<TurnJob> {
        self.rt.collect_tick_at(self.now + secs)
    }

    /// The lead takes the user's task (request 30 in the spec) in a turn that sends `parts`
    /// requests to dev-core (41, …). The turn ends; the task waits for the parts.
    fn lead_sends(&self, parts: usize) -> (u64, Vec<u64>) {
        let task = self.rt.user_message(self.lead, "the task".into()).unwrap().request_id;
        let job = start(&self.rt, self.now);
        assert_eq!(job.node.id, self.lead);
        let sent = (0..parts)
            .map(|i| {
                let out = self.rt.tool_send(self.lead, "dev-core", &format!("part {i}")).unwrap();
                assert!(out.get("warning").is_none(), "dev-core could work when it was sent");
                out["request_id"].as_u64().unwrap()
            })
            .collect();
        stream(&self.rt, &job, &success(Runtime::ClaudeCli), self.now);
        (task, sent)
    }

    /// The requests the status notices in `node`'s inbox are about.
    fn notices(&self, node: u64) -> Vec<u64> {
        let s = self.rt.lock();
        s.nodes[&node].inbox.iter().filter(|i| i.is_notice()).flat_map(|i| i.replies()).map(|r| r.child).collect()
    }

    fn log_has(&self, node: u64, text: &str) -> bool {
        self.rt.lock().nodes[&node].log.iter().any(|e| e.text.contains(text))
    }

    /// The same graph after a restart, with the backend's blocks.
    fn restarted(&self) -> AgentRuntime {
        let graph = self.rt.lock().graph.clone();
        let saved = serde_json::to_vec(&self.rt.snapshot(&graph)).unwrap();
        let again = AgentRuntime::inert();
        again.share_blocks(self.blocks.clone(), "graph-a");
        again.resume_project(&serde_json::from_slice(&saved).unwrap(), true);
        again
    }
}

fn only(jobs: Vec<TurnJob>, node: u64) -> TurnJob {
    assert_eq!(jobs.iter().map(|j| j.node.id).collect::<Vec<_>>(), vec![node]);
    jobs.into_iter().next().unwrap()
}

/// The marker of a turn's message.
fn nonce(prompt: &str) -> String {
    let at = prompt.find("· #").expect("a message header") + "· #".len();
    prompt[at..at + 6].to_string()
}

fn local(ms: i64) -> chrono::DateTime<chrono::Local> {
    chrono::Local.timestamp_millis_opt(ms).unwrap()
}

fn clock(ms: i64) -> String {
    local(ms).format("%b %-d %H:%M").to_string()
}

fn rfc3339(ms: i64) -> String {
    local(ms).to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// The Codex account as it reads when its weekly window ran out: it resets three days on.
fn weekly_used_up(now: i64) -> AccountQuota {
    AccountQuota {
        windows: vec![
            LimitWindow { label: window_label(300), used_percent: 20., resets_at: Some(now + 3600), minutes: None },
            LimitWindow {
                label: window_label(10080),
                used_percent: 100.,
                resets_at: Some(now + 3 * 86400),
                minutes: None,
            },
        ],
        ..Default::default()
    }
}

/// Puts `node` in a quota wait that doesn't know its reset (a backoff), begun at `since_ms`.
fn backoff_wait(rt: &AgentRuntime, node: u64, since_ms: i64, at_ms: i64) {
    let mut s = rt.lock();
    let n = s.nodes.get_mut(&node).unwrap();
    n.status = Status::Error;
    n.failure_kind = Some(FailureKind::Quota);
    n.quota_retry_at_ms = Some(at_ms);
    n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 5, at_ms });
    n.quota_known = false;
    n.quota_since_ms = Some(since_ms);
}

// ---- 5. list_peers ----

#[test]
fn list_peers_shows_a_limit_only_on_peers_a_limit_keeps_from_working() {
    let t = team_with(|g, lead| {
        let agy = agent(g, "researcher", Runtime::Agy);
        g.add_edge(lead, agy).unwrap();
    });
    let agy = t.rt.lock().graph.resolve("researcher").unwrap().id;
    let reset = chrono::Utc::now().timestamp_millis() + LONG_MS;
    t.block_codex(reset, 0);
    // An Antigravity limit makes no block: only that agent waits, without a known reset.
    let next_try = chrono::Utc::now().timestamp_millis() + 25 * 60_000 + 30_000;
    backoff_wait(&t.rt, agy, t.ms(0), next_try);

    let out = t.rt.tool_list_peers(t.lead, false);
    let peer = |name: &str| out["peers"].as_array().unwrap().iter().find(|p| p["name"] == name).unwrap().clone();
    assert_eq!(
        peer("dev-core")["limit"],
        json!({ "until": rfc3339(reset), "in": "2d 9h", "window": "weekly", "runtime": "codex",
                "known": true, "standing_in": null }),
        "an idle peer that the block would hold back"
    );
    assert_eq!(
        peer("researcher")["limit"],
        json!({ "until": rfc3339(next_try), "in": "26m", "window": "unknown", "runtime": "agy",
                "known": false, "standing_in": null }),
        "the next try when the reset is unknown"
    );
    assert!(peer("writer").get("limit").is_none(), "no limit, no field");
    assert_eq!(out["runtimes"], json!({ "codex": { "blocked_until": rfc3339(reset), "window": "weekly" } }));

    t.blocks.clear_covering(Runtime::CodexCli, None);
    let out = t.rt.tool_list_peers(t.lead, false);
    assert_eq!(out["runtimes"], json!({}));
    let core = out["peers"].as_array().unwrap().iter().find(|p| p["name"] == "dev-core").unwrap().clone();
    assert!(core.get("limit").is_none());

    // Quota-routing spec 6: how much of the week each account used, beside a block or alone.
    let now = chrono::Utc::now().timestamp();
    let week = LimitWindow {
        label: window_label(10080),
        used_percent: 82.,
        resets_at: Some(now + 2 * 86_400),
        minutes: Some(10080),
    };
    let reading = AccountQuota { windows: vec![week], observed_at: Some(now), ..Default::default() };
    crate::quota_ahead::remember(Runtime::CodexCli, &crate::quota::QuotaInfo::Available(reading));
    assert_eq!(
        t.rt.tool_list_peers(t.lead, false)["runtimes"],
        json!({ "codex": { "weekly_used": 82, "runs_out_before_reset": true } })
    );
    t.block_codex(reset, 0);
    assert_eq!(
        t.rt.tool_list_peers(t.lead, false)["runtimes"],
        json!({ "codex": { "blocked_until": rfc3339(reset), "window": "weekly", "weekly_used": 82,
                           "runs_out_before_reset": true } })
    );
}

/// A block whose time has passed is only kept for its probe: agents, `/api/graphs` and the app
/// don't see it any more, so leaders send work there again and someone tests it.
#[test]
fn a_block_whose_time_has_passed_is_no_limit_for_anyone() {
    let t = team();
    let reset = chrono::Utc::now().timestamp_millis() - super::WAKE_BUFFER_MS - 60_000;
    t.block_codex(reset, -3 * 86_400);
    // Another graph's agent holds the probe: dev-core, given work, waits for it.
    assert!(t.blocks.try_probe(CODEX, &super::Prober { graph: "graph-b".into(), node: 99 }));
    t.rt.user_message(t.core, "core task".into()).unwrap();
    assert!(t.rt.collect_tick_at(crate::quota::now_secs()).is_empty());
    assert!(t.rt.lock().nodes[&t.core].held_by_block, "the block is kept for its probe");

    let now_ms = chrono::Utc::now().timestamp_millis();
    assert!(t.blocks.current(now_ms).is_empty());
    let out = t.rt.tool_list_peers(t.lead, false);
    let core = out["peers"].as_array().unwrap().iter().find(|p| p["name"] == "dev-core").unwrap().clone();
    assert!(core.get("limit").is_none(), "{core}");
    assert_eq!(out["runtimes"], json!({}));
    let sent = t.rt.tool_send(t.lead, "dev-core", "more").unwrap();
    assert!(sent.get("warning").is_none(), "{sent}");
    assert!(super::held_agents(&t.rt.lock(), now_ms).is_empty());
    assert_eq!(t.blocks.list().len(), 1);
}

// ---- 6. Sending to a blocked peer ----

#[test]
fn sending_to_a_blocked_peer_warns_and_gives_no_status_turn_later() {
    let t = team();
    let reset = chrono::Utc::now().timestamp_millis() + LONG_MS;
    t.block_codex(reset, 0);
    let out = t.rt.tool_send(t.lead, "dev-core", "fix the parser").unwrap();
    let id = out["request_id"].as_u64().unwrap();
    assert_eq!(
        out["warning"],
        json!(format!(
            "dev-core can't start until {} (Codex weekly limit, 2d 9h). It will do this then. To get it sooner, cancel it with cancel_request({id}) and ask another peer.",
            clock(reset)
        ))
    );
    {
        let s = t.rt.lock();
        assert!(s.requests[&id].open && s.requests[&id].limit_notice_ms.is_some(), "sent, and the sender knows");
        assert_eq!(s.nodes[&t.core].inbox.front(), Some(&InboxItem::Request(id)));
    }
    let to_writer = t.rt.tool_send(t.lead, "writer", "write it up").unwrap();
    assert!(to_writer.get("warning").is_none());
    let writer_job = only(t.tick(1), t.writer);
    stream(&t.rt, &writer_job, &success(Runtime::ClaudeCli), t.now + 1);
    for secs in [2, 60, 3600] {
        let jobs = t.tick(secs);
        assert!(jobs.iter().all(|j| !j.prompt.contains("[status of your request")), "no status turn");
    }
    assert!(t.rt.lock().nodes[&t.core].held_by_block);
    assert!(t.notices(t.lead).is_empty());
}

#[test]
fn posting_to_a_group_warns_once_for_each_blocked_member() {
    let mut g = Graph::default();
    let gid = g.add_group(GroupKind::Vector, 4, Runtime::ClaudeCli, 0., 0.);
    let m = g.group(gid).unwrap().members.clone();
    for &codex in &m[1..3] {
        g.node_mut(codex).unwrap().runtime = Runtime::CodexCli;
    }
    let blocks = Arc::<RuntimeBlocks>::default();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "graph-a");
    rt.sync_graph(&g);
    let reset = chrono::Utc::now().timestamp_millis() + LONG_MS;
    blocks.record(CODEX, reset, QuotaWindow::Weekly, "dev-ops", "graph-b", reset - LONG_MS);

    let out = rt.tool_post_group(m[0], "split it", &[]).unwrap();
    let sent = out["sent"].as_array().unwrap();
    assert_eq!(sent.len(), 3, "sent to everyone anyway");
    let name = |id: u64| rt.lock().graph.node(id).unwrap().name.clone();
    let id_of = |member: u64| sent.iter().find(|x| x["to"] == name(member)).unwrap()["request_id"].as_u64().unwrap();
    let line = |member: u64| {
        format!(
            "{} can't start until {} (Codex weekly limit, 2d 9h). It will do this then. To get it sooner, cancel it with cancel_request({}) and ask another peer.",
            name(member),
            clock(reset),
            id_of(member)
        )
    };
    assert_eq!(out["warning"], json!(format!("{}\n{}", line(m[1]), line(m[2]))));
    let (blocked, free) = (id_of(m[1]), id_of(m[3]));
    let s = rt.lock();
    assert!(s.requests[&blocked].limit_notice_ms.is_some());
    assert!(s.requests[&free].limit_notice_ms.is_none(), "a Claude member can work");
    drop(s);
    let only_claude = rt.tool_post_group(m[0], "you", &[name(m[3])]).unwrap();
    assert!(only_claude.get("warning").is_none());
}

// ---- 7. The status turn ----

#[test]
fn a_long_block_gives_the_sender_one_status_turn_and_leaves_its_requests_open() {
    let t = team();
    let (task, parts) = t.lead_sends(1);
    let part = parts[0];
    let reset = t.ms(0) + LONG_MS;
    t.block_codex(reset, 0);
    assert!(t.tick(1).is_empty(), "the turn starts on the next tick");
    assert!(t.rt.lock().nodes[&t.core].held_by_block);
    assert_eq!(t.notices(t.lead), vec![part]);
    {
        let s = t.rt.lock();
        let n = &s.nodes[&t.lead];
        let notice = n.inbox.front().unwrap();
        assert_eq!(notice.reply_child(), Some(part));
        assert!(matches!(notice, InboxItem::Reply { from, error: false, notice: true, .. } if *from == t.core));
        assert_eq!(s.requests[&part].limit_notice_ms, Some(t.ms(1)));
    }

    let job = only(t.tick(2), t.lead);
    let n = nonce(&job.prompt);
    assert_eq!(
        job.prompt,
        format!(
            "[status of your request {part}, from system · #{n}] (you sent it to dev-core while handling request {task})\n\
             dev-core can't start your request until {} (Codex weekly limit, 2d 9h from now). It is still queued and will run then.\n\
             --- end #{n}\n\n\
             Choose one:\n\
             - Wait: just end your turn.\n\
             - Hand it to someone else: cancel_request({part}), then send the work to another peer (list_peers shows who can work now).\n\
             - If only the user can decide, ask them.\n\
             Request {task} is still open; don't answer it until the work is done.",
            clock(reset)
        )
    );
    {
        let s = t.rt.lock();
        assert_eq!(s.nodes[&t.lead].active, Some(task));
        assert!(s.requests[&part].open, "the request is not closed");
        assert_eq!(s.requests[&task].pending, 1, "the parent still waits for it");
        assert_eq!(s.nodes[&t.lead].turns, 2, "the turn counts");
        assert_eq!(s.total_turns, 2);
    }
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    {
        let s = t.rt.lock();
        let lines: Vec<_> = s.nodes[&t.lead].log.iter().filter(|e| e.turn_id == Some(job.turn_seq)).collect();
        assert!(lines.iter().any(|e| e.text.contains("한도 대기")), "{lines:?}");
        assert!(lines.iter().all(|e| e.turn_req == Some(task)), "the turn works on the parent: {lines:?}");
        assert!(s.requests[&task].open, "the end of the turn doesn't answer the parent");
        assert_eq!(s.requests[&task].pending, 1);
        assert!(s.requests[&part].open && s.requests[&part].started_ms.is_none());
        assert_eq!(s.nodes[&t.core].inbox.front(), Some(&InboxItem::Request(part)));
    }
    for secs in [3, 60, 3600, 86_400] {
        assert!(t.tick(secs).is_empty(), "once per block");
    }
}

#[test]
fn another_agent_hitting_the_same_limit_gives_no_second_status_turn() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    let reset = t.ms(0) + LONG_MS;
    t.block_codex(reset, 0);
    t.tick(1);
    let job = only(t.tick(2), t.lead);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    // An agent elsewhere hits the same weekly limit while it lasts: the same block.
    t.blocks.record(CODEX, reset, QuotaWindow::Weekly, "dev-db", "graph-b", t.ms(100));
    assert_eq!(t.blocks.list()[0].observed_ms, t.ms(0), "when it began stays");
    for secs in [101, 102, 3600] {
        assert!(t.tick(secs).is_empty(), "once per request per block");
    }
    assert!(t.notices(t.lead).is_empty());
    assert!(t.rt.lock().requests[&parts[0]].open);
}

/// "지금 재시도" before the block's time: the probe hits the same limit again. That is still the
/// same block, so the senders are not told a second time.
#[test]
fn a_probe_failing_again_before_the_time_gives_no_second_status_turn() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    assert!(t.rt.lock().requests[&parts[0]].open);
    let reset = t.ms(0) + LONG_MS;
    t.block_codex(reset, 0);
    t.tick(1);
    let job = only(t.tick(2), t.lead);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    let me = t.rt.lock().blocks.me(t.core);
    assert!(t.blocks.try_probe(CODEX, &me));
    t.blocks.record_by(CODEX, reset + 60_000, QuotaWindow::Weekly, "dev-core", "graph-a", t.ms(100), Some(&me));
    t.blocks.end_probe(CODEX, &me);
    let block = &t.blocks.list()[0];
    assert_eq!(block.observed_ms, t.ms(0), "when it began stays");
    assert_eq!(block.reset_ms, reset + 60_000, "the probe's answer is the new time");
    for secs in [101, 102, 3600] {
        assert!(t.tick(secs).is_empty(), "once per request per block");
    }
    assert!(t.notices(t.lead).is_empty());
}

#[test]
fn a_status_turn_is_not_given_again_after_a_restart() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    let job = only(t.tick(2), t.lead);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    let told = t.rt.lock().requests[&parts[0]].limit_notice_ms;
    assert!(told.is_some());

    let again = t.restarted();
    assert_eq!(again.lock().requests[&parts[0]].limit_notice_ms, told, "saved");
    for secs in [3, 60, 3600] {
        assert!(again.collect_tick_at(t.now + secs).is_empty());
    }
    assert!(again.lock().nodes[&t.core].held_by_block);
    assert!(again.lock().nodes[&t.lead].inbox.is_empty());
}

#[test]
fn an_unread_status_notice_is_saved_and_read_after_a_restart() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    let again = t.restarted();
    let job = only(again.collect_tick_at(t.now + 2), t.lead);
    assert!(job.prompt.contains(&format!("[status of your request {}, from system", parts[0])));
    stream(&again, &job, &success(Runtime::ClaudeCli), t.now + 2);
    assert!(again.collect_tick_at(t.now + 60).is_empty());
    assert!(again.lock().requests[&parts[0]].open);
}

#[test]
fn three_held_requests_make_one_status_turn() {
    let t = team();
    let (task, parts) = t.lead_sends(3);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    assert_eq!(t.notices(t.lead), parts);
    let job = only(t.tick(2), t.lead);
    assert!(
        job.prompt.starts_with("3 of your requests are held back by usage limits; here is the status of each.\n\n")
    );
    for part in &parts {
        assert!(job.prompt.contains(&format!("[status of your request {part}, from system")));
    }
    let ids = parts.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
    assert!(job.prompt.contains(&format!("- Hand it to someone else: cancel_request for each ({ids}), then")));
    assert_eq!(job.prompt.matches(&format!("Request {task} is still open")).count(), 1);
    assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty());
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
    assert!(t.tick(60).is_empty());
}

#[test]
fn a_status_notice_is_never_held_back_or_batched_with_replies() {
    for wait_all in [true, false] {
        let t = team();
        t.rt.lock().graph.node_mut(t.lead).unwrap().wait_all_replies = wait_all;
        let task = t.rt.user_message(t.lead, "the task".into()).unwrap().request_id;
        let job = start(&t.rt, t.now);
        let part = t.rt.tool_send(t.lead, "dev-core", "part").unwrap()["request_id"].as_u64().unwrap();
        let other = t.rt.tool_send(t.lead, "writer", "other part").unwrap()["request_id"].as_u64().unwrap();
        stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
        t.block_codex(t.ms(0) + LONG_MS, 0);
        let writer = only(t.tick(1), t.writer);
        stream(&t.rt, &writer, &success(Runtime::ClaudeCli), t.now + 1);
        {
            let s = t.rt.lock();
            assert_eq!(s.requests[&task].pending, 1, "dev-core's part is still open");
            assert_eq!(s.nodes[&t.lead].inbox.len(), 2, "the notice and writer's reply");
        }
        let job = only(t.tick(2), t.lead);
        assert!(job.prompt.contains(&format!("[status of your request {part}, from system")), "wait_all {wait_all}");
        assert!(!job.prompt.contains("reply to your request"), "by itself (wait_all {wait_all})");
        let left: Vec<_> = t.rt.lock().nodes[&t.lead].inbox.iter().cloned().collect();
        assert!(matches!(left.as_slice(), [InboxItem::Reply { child, notice: false, .. }] if *child == other));
        stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 2);
        let next = t.tick(3);
        if wait_all {
            assert!(next.is_empty(), "the reply still waits for the other part");
        } else {
            assert!(only(next, t.lead).prompt.contains(&format!("[reply to your request {other}, from writer")));
        }
    }
}

#[test]
fn a_short_block_gives_no_status_turn() {
    let t = team();
    t.lead_sends(1);
    t.block_codex(t.ms(0) + 30 * 60_000, 0);
    assert!(t.tick(1).is_empty());
    assert!(t.rt.lock().nodes[&t.core].held_by_block);
    for secs in [2, 60, 20 * 60] {
        assert!(t.tick(secs).is_empty());
    }
    assert!(t.notices(t.lead).is_empty());
}

#[test]
fn an_unknown_reset_gives_the_status_turn_after_half_an_hour_even_over_a_restart() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    let at = t.ms(3600);
    backoff_wait(&t.rt, t.core, t.ms(0), at);
    assert!(t.tick(29 * 60).is_empty());
    assert!(t.notices(t.lead).is_empty(), "not after 29 minutes");

    let again = t.restarted();
    assert!(again.collect_tick_at(t.now + 30 * 60 + 1).is_empty());
    let job = only(again.collect_tick_at(t.now + 30 * 60 + 2), t.lead);
    let span = super::limit_notice::span(t.ms(30 * 60 + 1), at);
    assert!(
        job.prompt.contains(&format!(
            "dev-core can't start your request until {} (Codex limit, reset time unknown, {span} from now). It is still queued and will run then.",
            clock(at)
        )),
        "{}",
        job.prompt
    );
    assert!(job.prompt.contains(&format!("[status of your request {}, from system", parts[0])));
}

#[test]
fn a_new_long_block_after_the_old_one_ended_notifies_again() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(60);
    let job = only(t.tick(120), t.lead);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now + 120);

    // A turn somewhere got through: dev-core starts the request, and hits the weekly limit.
    t.blocks.clear_covering(Runtime::CodexCli, None);
    let core = only(t.tick(180), t.core);
    crate::quota::with_test_codex_quota(weekly_used_up(t.now + 180), || {
        stream(&t.rt, &core, &[failure(Runtime::CodexCli, CODEX_LIMIT)], t.now + 180)
    });
    assert_eq!(t.blocks.list()[0].observed_ms, t.ms(180));
    assert!(t.tick(240).is_empty());
    assert_eq!(t.notices(t.lead), parts, "a new block, a new notice");
    let job = only(t.tick(300), t.lead);
    assert!(job.prompt.contains(&format!("[status of your request {}, from system", parts[0])));
    assert!(job.prompt.contains("(Codex weekly limit, 2d 23h from now)"), "{}", job.prompt);
}

#[test]
fn a_sender_that_is_itself_held_back_hears_of_it_once_it_is_free() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    // The lead waits two days for its own limit, with other work queued.
    let more = {
        let mut s = t.rt.lock();
        let more = s.new_request(Party::User, t.lead, "more".into(), None);
        let n = s.nodes.get_mut(&t.lead).unwrap();
        let at = t.ms(2 * 86_400);
        n.status = Status::Error;
        n.failure_kind = Some(FailureKind::Quota);
        n.quota_retry_at_ms = Some(at);
        n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: at });
        n.quota_known = true;
        n.quota_since_ms = Some(t.ms(0));
        more
    };
    t.block_codex(t.ms(0) + LONG_MS, 0);
    assert!(t.tick(1).is_empty());
    assert!(t.rt.lock().nodes[&t.core].held_by_block);
    assert!(t.notices(t.lead).is_empty(), "not while the lead can't work either");

    {
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&t.lead).unwrap();
        n.quota_retry_at_ms = Some(t.ms(2));
        n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: t.ms(2) });
    }
    let job = only(t.tick(3), t.lead);
    assert!(job.prompt.contains(&format!("[request {more} from user")));
    assert_eq!(t.notices(t.lead), parts, "dev-core is still held back");
}

#[test]
fn no_status_turn_for_the_users_requests_or_for_finished_work() {
    let t = team();
    let (task, parts) = t.lead_sends(1);
    let user = t.rt.user_message(t.core, "from the user".into()).unwrap().request_id;
    // The lead answered its task: an answer to the part would come late.
    t.rt.lock().deliver_reply(task, "done without it".into(), false);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    assert!(t.tick(1).is_empty());
    for secs in [2, 3600] {
        assert!(t.tick(secs).is_empty());
    }
    let s = t.rt.lock();
    assert!(s.nodes[&t.core].held_by_block);
    assert!(s.nodes.values().all(|n| !n.inbox.iter().any(InboxItem::is_notice)));
    assert!(s.requests[&user].limit_notice_ms.is_none() && s.requests[&parts[0]].limit_notice_ms.is_none());
}

// ---- 8. Races ----

#[test]
fn a_status_notice_whose_request_closed_is_dropped_and_only_the_reply_is_delivered() {
    for how in ["answered", "stopped", "deadline"] {
        let t = team();
        let (task, parts) = t.lead_sends(1);
        let part = parts[0];
        t.block_codex(t.ms(0) + LONG_MS, 0);
        t.tick(1);
        assert_eq!(t.notices(t.lead), vec![part]);
        match how {
            "answered" => t.rt.lock().deliver_reply(part, "done anyway".into(), false),
            "stopped" => t.rt.stop_node(t.core),
            _ => {
                let mut s = t.rt.lock();
                s.graph.limits.max_wait_min = Some(1);
                s.requests.get_mut(&task).unwrap().waited_ms = 120_000;
                assert!(super::scheduler::expire_wait_deadlines(&mut s, Instant::now()));
            }
        }
        assert!(!t.rt.lock().requests[&part].open, "{how}");
        let job = only(t.tick(2), t.lead);
        assert!(!job.prompt.contains("[status of"), "{how}: {}", job.prompt);
        let tag = if how == "answered" { "reply to" } else { "error for" };
        assert!(job.prompt.contains(&format!("[{tag} your request {part}, from dev-core")), "{how}");
        assert!(t.log_has(t.lead, &format!("지난 상태 알림 (req {part}, dev-core)")), "{how}");
        assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty());
    }
}

/// The work the held request was sent for is over (its request was answered meanwhile): the
/// status notice still waiting to be read is old news (spec 2.3).
#[test]
fn a_status_notice_whose_parent_closed_is_dropped() {
    let t = team();
    let (task, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    assert_eq!(t.notices(t.lead), parts);
    t.rt.lock().deliver_reply(task, "done without it".into(), false);
    assert!(t.rt.lock().requests[&parts[0]].open, "the part itself is still open");
    assert!(t.tick(2).is_empty(), "no status turn");
    assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty());
    assert!(t.log_has(t.lead, &format!("지난 상태 알림 (req {}, dev-core)", parts[0])));
}

#[test]
fn a_status_notice_past_the_turn_cap_is_dropped_without_closing_the_parent() {
    let t = team();
    let (task, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    t.rt.lock().graph.node_mut(t.lead).unwrap().max_turns = 1;
    assert!(t.tick(2).is_empty());
    let s = t.rt.lock();
    assert!(s.nodes[&t.lead].inbox.is_empty(), "dropped");
    assert!(s.requests[&task].open && s.requests[&task].status == RequestStatus::Open, "the parent stays open");
    assert_eq!(s.requests[&task].pending, 1);
    assert!(s.requests[&parts[0]].open);
    drop(s);
    assert!(t.log_has(t.lead, &format!("상태 알림 (req {}, dev-core)을 전하지 못했어요", parts[0])));
}

/// A notice can only be there for a request with no other open child when something closed its
/// children under it (here: the part is closed, its notice not yet dropped); even then it doesn't
/// keep the turn from answering.
#[test]
fn a_status_notice_does_not_keep_a_turn_from_answering_its_request() {
    let t = team();
    let task = t.rt.user_message(t.lead, "the task".into()).unwrap().request_id;
    let job = start(&t.rt, t.now);
    {
        let mut s = t.rt.lock();
        let part = s.new_request(Party::Node(t.lead), t.core, "part".into(), Some(task));
        s.requests.get_mut(&task).unwrap().pending = 0;
        let closed = s.requests.get_mut(&part).unwrap();
        closed.open = false;
        closed.status = RequestStatus::Cancelled;
        let notice = InboxItem::Reply { child: part, from: t.core, content: "held".into(), error: false, notice: true };
        s.nodes.get_mut(&t.lead).unwrap().inbox.push_back(notice);
    }
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    let s = t.rt.lock();
    assert_eq!(s.requests[&task].status, RequestStatus::Answered);
    assert_eq!(s.requests[&task].reply.as_deref(), Some("finished"));
}

#[test]
fn status_notices_are_not_shown_as_waiting_messages_but_are_saved() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    {
        let s = t.rt.lock();
        let n = &s.nodes[&t.lead];
        assert_eq!(n.inbox.len(), 1);
        assert_eq!(n.queued(), 0, "`queued` of mirror and /state");
        assert!(n.flat_inbox().is_empty(), "`inbox` of mirror and /state");
        assert!(super::waiting_inbox(n, &s.requests).is_empty(), "waiting messages");
    }
    let graph = t.rt.lock().graph.clone();
    let saved = t.rt.snapshot(&graph);
    let inbox = &saved.queues[&t.lead].inbox;
    assert!(matches!(inbox.as_slice(), [InboxItem::Reply { child, notice: true, .. }] if *child == parts[0]));
    let text = serde_json::to_value(&inbox[0]).unwrap();
    assert_eq!(text["Reply"]["notice"], json!(true));

    // What older versions wrote and read stays the same.
    let reply = InboxItem::Reply { child: 7, from: 2, content: "hi".into(), error: false, notice: false };
    let old = json!({ "Reply": { "child": 7, "from": 2, "content": "hi", "error": false } });
    assert_eq!(serde_json::to_value(&reply).unwrap(), old);
    assert_eq!(serde_json::from_value::<InboxItem>(old).unwrap(), reply);
    let request = serde_json::to_value(&t.rt.lock().requests[&parts[0]]).unwrap();
    assert!(request.get("limit_notice_ms").is_some());
    let fresh = t.rt.lock().new_request(Party::User, t.writer, "x".into(), None);
    assert!(serde_json::to_value(&t.rt.lock().requests[&fresh]).unwrap().get("limit_notice_ms").is_none());
}

#[test]
fn a_status_notice_is_dropped_when_the_held_peer_started_the_request() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    assert_eq!(t.notices(t.lead), parts);
    t.blocks.clear_covering(Runtime::CodexCli, None);
    let job = only(t.tick(2), t.core);
    assert!(job.prompt.contains(&format!("[request {} from lead", parts[0])));
    assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty());
    assert!(t.log_has(t.lead, &format!("지난 상태 알림 (req {}, dev-core)", parts[0])));
}

/// The held peer started the request while the sender was busy, then waits for a limit again
/// (a short one, or one without a known reset): the notice is still old news.
#[test]
fn a_status_notice_is_dropped_when_the_held_peer_started_the_request_and_waits_again() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, -120);
    t.rt.user_message(t.lead, "meanwhile".into()).unwrap();
    // A minute before now (turns record the real time they start): dev-core is held, the lead
    // takes its new message and hears of the block.
    let lead = only(t.tick(-60), t.lead);
    assert_eq!(t.notices(t.lead), parts);
    t.blocks.clear_covering(Runtime::CodexCli, None);
    let core = only(t.tick(0), t.core);
    crate::quota::with_test_codex_quota(AccountQuota::default(), || {
        stream(&t.rt, &core, &[failure(Runtime::CodexCli, CODEX_LIMIT)], t.now)
    });
    assert!(t.rt.lock().nodes[&t.core].quota_retry_at_ms.is_some(), "waits again");
    stream(&t.rt, &lead, &success(Runtime::ClaudeCli), t.now);
    assert!(t.tick(1).is_empty());
    assert!(t.rt.lock().nodes[&t.lead].inbox.is_empty());
    assert!(t.log_has(t.lead, &format!("지난 상태 알림 (req {}, dev-core)", parts[0])));
}

#[test]
fn a_status_notice_waiting_to_be_read_keeps_the_deadline_clock_above_paused() {
    let t = team_with(|g, lead| {
        let boss = agent(g, "boss", Runtime::ClaudeCli);
        g.add_edge(boss, lead).unwrap();
    });
    let boss = t.rt.lock().graph.resolve("boss").unwrap().id;
    let (top, mid) = {
        let mut s = t.rt.lock();
        let top = s.new_request(Party::User, boss, "the project".into(), None);
        let mid = s.new_request(Party::Node(boss), t.lead, "your share".into(), Some(top));
        s.new_request(Party::Node(t.lead), t.core, "part".into(), Some(mid));
        for r in [top, mid] {
            s.requests.get_mut(&r).unwrap().started_ms = Some(t.ms(0));
        }
        s.nodes.get_mut(&boss).unwrap().inbox.clear();
        s.nodes.get_mut(&t.lead).unwrap().inbox.clear();
        (top, mid)
    };
    t.block_codex(t.ms(0) + LONG_MS, 0);
    assert!(t.tick(1).is_empty());
    assert_eq!(t.notices(t.lead).len(), 1);
    let mut s = t.rt.lock();
    let later = Instant::now() + Duration::from_secs(5 * 60);
    super::scheduler::expire_wait_deadlines(&mut s, later);
    super::scheduler::expire_wait_deadlines(&mut s, later + Duration::from_secs(60));
    assert_eq!(s.requests[&top].waited_ms, 0, "the boss's clock stays paused");
    assert_eq!(s.requests[&mid].waited_ms, 0);
}

#[test]
fn a_status_notice_for_a_request_without_a_parent_says_nobody_waits() {
    let t = team();
    // Sent outside any turn: it stands on its own.
    let part = t.rt.tool_send(t.lead, "dev-core", "look into it").unwrap()["request_id"].as_u64().unwrap();
    assert_eq!(t.rt.lock().requests[&part].parent, None);
    let reset = t.ms(0) + LONG_MS;
    t.block_codex(reset, 0);
    t.tick(1);
    let job = only(t.tick(2), t.lead);
    let n = nonce(&job.prompt);
    assert_eq!(
        job.prompt,
        format!(
            "[status of your request {part}, from system · #{n}]\n\
             dev-core can't start your request until {} (Codex weekly limit, 2d 9h from now). It is still queued and will run then.\n\
             --- end #{n}\n\n\
             Choose one:\n\
             - Wait: just end your turn.\n\
             - Hand it to someone else: cancel_request({part}), then send the work to another peer (list_peers shows who can work now).\n\
             - If only the user can decide, ask them.\n\
             Nobody is waiting on you for this; decide whether it still matters.",
            clock(reset)
        )
    );
    assert_eq!(t.rt.lock().nodes[&t.lead].active, None);
}

#[test]
fn a_status_notice_retried_after_a_network_error_is_dropped_if_its_request_closed() {
    let t = team();
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    let job = only(t.tick(2), t.lead);
    stream(&t.rt, &job, &[failure(Runtime::ClaudeCli, "connection reset by peer")], t.now + 2);
    assert!(t.rt.lock().nodes[&t.lead].retry.is_some_and(|r| r.kind == FailureKind::Network));
    assert_eq!(t.notices(t.lead), parts, "back in line for the retry");
    t.rt.lock().deliver_reply(parts[0], "done anyway".into(), false);
    let job = only(t.tick(60), t.lead);
    assert!(!job.prompt.contains("[status of") && !job.prompt.contains("[resumed]"), "{}", job.prompt);
    assert!(job.prompt.contains(&format!("[reply to your request {}, from dev-core", parts[0])));
}

#[test]
fn a_status_notice_is_ready_unless_it_is_old_news() {
    let t = team();
    t.rt.lock().graph.node_mut(t.lead).unwrap().wait_all_replies = true;
    let (_, parts) = t.lead_sends(1);
    t.block_codex(t.ms(0) + LONG_MS, 0);
    t.tick(1);
    let mut s = t.rt.lock();
    assert!(super::scheduler::has_ready_inbox_item(&s, t.lead, true), "not held, though the parent waits");
    assert!(!super::scheduler::has_ready_inbox_item(&s, t.lead, false));
    s.deliver_reply(parts[0], "done".into(), true);
    s.nodes.get_mut(&t.lead).unwrap().inbox.retain(InboxItem::is_notice);
    assert!(!super::scheduler::has_ready_inbox_item(&s, t.lead, true), "its request closed");
}

// ---- 4. The system prompt ----

#[test]
fn the_system_prompt_tells_agents_about_usage_limits() {
    let t = team();
    let s = t.rt.lock();
    let text = s.system_text(s.graph.node(t.lead).unwrap());
    assert!(text.contains(
        "- Usage limits: list_peers shows a \"limit\" on a peer that can't work until a given time. Don't send new work there unless it can wait. If something you sent is stuck behind a limit, you get a turn saying so: wait, or cancel_request and give the work to another peer that can do it. If a runtime is close to its weekly limit (runs_out_before_reset), prefer peers on another runtime for work any of them can do.\n"
    ));
    assert!(text.contains(
        "Use include_archived=true when you need retired peers. A peer with \"limit\" can't work until then; prefer another peer for new work, or ask the user.\n"
    ));
}
