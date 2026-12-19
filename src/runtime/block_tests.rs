//! Usage-limit blocks shared by every graph of a backend (quota-routing spec 1.1–1.3, §11 stage 1).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::health::FailureKind;
use super::resume_tests::{failure, local, restarted, start, stream, success};
use super::scheduler::TurnOutcome;
use super::{AgentRuntime, InboxItem, LogKind, RetryState, RuntimeBlocks, Status};
use crate::model::{Graph, Runtime};
use crate::quota::{AccountQuota, LimitWindow, QuotaScope, QuotaWindow, window_label};

const CODEX_LIMIT: &str = "You've hit your usage limit.";

/// A graph of `agents` (name, CLI, model) whose runtime shares `blocks` as graph `graph`.
fn runtime(blocks: &Arc<RuntimeBlocks>, graph: &str, agents: &[(&str, Runtime, &str)]) -> (AgentRuntime, Vec<u64>) {
    let mut g = Graph::default();
    let ids = agents
        .iter()
        .map(|(name, runtime, model)| {
            let id = g.add_agent(*runtime, 0., 0.);
            let n = g.node_mut(id).unwrap();
            n.name = name.to_string();
            n.model = model.to_string();
            n.timeout_min = 10_000;
            n.max_turn_wall_min = 10_000;
            id
        })
        .collect();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), graph);
    rt.sync_graph(&g);
    (rt, ids)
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

/// `node` (the only one with mail) starts a turn that fails on the Codex limit; the account's
/// weekly window is what ran out, though the text doesn't say so.
fn fail_on_weekly(rt: &AgentRuntime, now: i64) {
    let job = start(rt, now);
    crate::quota::with_test_codex_quota(weekly_used_up(now), || {
        stream(rt, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], now)
    });
}

fn hold_lines(rt: &AgentRuntime, node: u64) -> Vec<String> {
    let s = rt.lock();
    s.nodes[&node].log.iter().filter(|e| e.text.contains("까지 막혀 있어요")).map(|e| e.text.clone()).collect()
}

fn wake_lines(rt: &AgentRuntime, node: u64) -> usize {
    rt.lock().nodes[&node].log.iter().filter(|e| e.kind == LogKind::System && e.text.starts_with('♻')).count()
}

fn ids(jobs: &[super::scheduler::TurnJob]) -> Vec<u64> {
    let mut ids: Vec<u64> = jobs.iter().map(|j| j.node.id).collect();
    ids.sort_unstable();
    ids
}

/// What a node's waiting looks like from outside.
fn wait_of(rt: &AgentRuntime, node: u64) -> (Status, Option<i64>, Option<RetryState>, bool, usize) {
    let s = rt.lock();
    let n = &s.nodes[&node];
    (n.status, n.quota_retry_at_ms, n.retry, n.held_by_block, n.log.len())
}

/// dev-core (graph A) hit the weekly Codex limit; dev-ui (graph B) and dev-api (graph A) have
/// work for Codex and are held by the block.
struct Blocked {
    blocks: Arc<RuntimeBlocks>,
    a: AgentRuntime,
    b: AgentRuntime,
    core: u64,
    api: u64,
    ui: u64,
    now: i64,
    wake: i64,
}

fn blocked() -> Blocked {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) =
        runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, ""), ("dev-api", Runtime::CodexCli, "")]);
    let (b, b_ids) = runtime(&blocks, "graph-b", &[("dev-ui", Runtime::CodexCli, "")]);
    let (core, api, ui) = (a_ids[0], a_ids[1], b_ids[0]);
    let now = local(12, 17, 9, 0, 0);
    a.user_message(core, "core task".into()).unwrap();
    fail_on_weekly(&a, now);
    a.user_message(api, "api task".into()).unwrap();
    b.user_message(ui, "ui task".into()).unwrap();
    assert!(a.collect_tick_at(now + 1).is_empty());
    assert!(b.collect_tick_at(now + 1).is_empty());
    assert!(a.lock().nodes[&api].held_by_block && b.lock().nodes[&ui].held_by_block);
    let wake = (now + 3 * 86400 + 15) * 1000;
    Blocked { blocks, a, b, core, api, ui, now, wake }
}

// ---- 1. A known limit holds back the same CLI in every graph ----

#[test]
fn a_known_limit_holds_back_the_same_cli_in_another_graph_without_starting_its_request() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) = runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, "")]);
    let (b, b_ids) =
        runtime(&blocks, "graph-b", &[("dev-ui", Runtime::CodexCli, ""), ("writer", Runtime::ClaudeCli, "")]);
    let (core, ui, writer) = (a_ids[0], b_ids[0], b_ids[1]);
    let now = local(12, 17, 9, 0, 0);
    a.user_message(core, "core task".into()).unwrap();
    fail_on_weekly(&a, now);

    let list = blocks.list();
    assert_eq!(list.len(), 1, "one block for the account");
    let block = &list[0];
    assert_eq!(
        (block.runtime, block.scope, block.window),
        (Runtime::CodexCli, QuotaScope::Account, QuotaWindow::Weekly)
    );
    assert_eq!(block.reset_ms, (now + 3 * 86400) * 1000, "before the wake-up buffer");
    assert_eq!(
        (block.first_node.as_str(), block.graph.as_str(), block.observed_ms),
        ("dev-core", "graph-a", now * 1000)
    );
    let wake = a.lock().nodes[&core].quota_retry_at_ms.unwrap();
    assert_eq!(wake, block.reset_ms + 15_000);

    let asked = b.user_message(ui, "fix the layout".into()).unwrap().request_id;
    b.user_message(writer, "write the notes".into()).unwrap();
    assert_eq!(ids(&b.collect_tick_at(now + 1)), vec![writer], "a Claude agent is not held back");
    {
        let s = b.lock();
        let n = &s.nodes[&ui];
        assert!(n.held_by_block);
        assert_eq!(n.quota_retry_at_ms, Some(wake), "the same time as the agent that hit the limit");
        assert_eq!(n.retry, Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: wake }));
        assert_eq!((n.failure_kind, n.status), (Some(FailureKind::Quota), Status::Error));
        assert!(n.quota_known);
        assert_eq!(n.inbox.front(), Some(&InboxItem::Request(asked)), "the request stays queued");
        assert!(!n.resumed && n.turns == 0 && n.active.is_none());
        assert!(s.requests[&asked].open && s.requests[&asked].started_ms.is_none(), "never started");
        // What `graphs_status` counts: a retry, not an error.
        assert_eq!(s.nodes.values().filter(|n| n.status == Status::Error && n.retry.is_none()).count(), 0);
        assert_eq!(s.nodes.values().filter(|n| n.retry.is_some()).count(), 1);
    }
    assert_eq!(
        hold_lines(&b, ui),
        vec![
            "⏳ Codex 한도가 12월 20일 09:00까지 막혀 있어요. dev-core가 먼저 걸렸어요. 그때 이어서 해요.".to_string()
        ]
    );
    let before = wait_of(&b, ui);
    assert!(b.collect_tick_at(now + 60).is_empty());
    assert_eq!(wait_of(&b, ui), before, "later ticks write nothing");

    // Not started, so the user can still change it or take it back.
    b.edit_queued(asked, "fix the header".into()).unwrap();
    b.cancel_queued(asked).unwrap();
    assert!(b.collect_tick_at(now + 61).is_empty());
    let s = b.lock();
    let n = &s.nodes[&ui];
    assert!(!n.held_by_block && n.retry.is_none() && n.quota_retry_at_ms.is_none());
    assert_eq!(n.status, Status::Idle, "nothing left to wait for");
}

// ---- 2. What makes a block, and whom it holds ----

#[test]
fn a_limit_without_a_known_reset_makes_no_block() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) = runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, "")]);
    let (b, b_ids) = runtime(&blocks, "graph-b", &[("dev-ui", Runtime::CodexCli, "")]);
    let now = local(12, 17, 9, 0, 0);
    a.user_message(a_ids[0], "core task".into()).unwrap();
    let job = start(&a, now);
    crate::quota::with_test_codex_quota(AccountQuota::default(), || {
        stream(&a, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], now)
    });
    let n_wait = a.lock().nodes[&a_ids[0]].quota_retry_at_ms;
    assert_eq!(n_wait, Some((now + 120) * 1000), "backoff");
    assert!(!a.lock().nodes[&a_ids[0]].quota_known);
    assert!(blocks.list().is_empty());
    b.user_message(b_ids[0], "ui task".into()).unwrap();
    assert_eq!(ids(&b.collect_tick_at(now + 1)), vec![b_ids[0]]);
}

#[test]
fn an_antigravity_limit_makes_no_block() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) = runtime(&blocks, "graph-a", &[("gem", Runtime::Agy, "")]);
    let now = local(12, 17, 9, 0, 0);
    a.user_message(a_ids[0], "task".into()).unwrap();
    let job = start(&a, now);
    let mut s = a.lock();
    let seq = job.turn_seq;
    let text =
        format!("usage limit · resets {}", chrono::DateTime::from_timestamp(now + 86400, 0).unwrap().to_rfc3339());
    let out = TurnOutcome { error: Some(text), ..Default::default() };
    assert!(super::scheduler::finish_turn_locked_at(&mut s, a_ids[0], seq, out, now));
    assert_eq!(s.nodes[&a_ids[0]].quota_retry_at_ms, Some((now + 86400 + 15) * 1000), "it waits by itself");
    drop(s);
    assert!(blocks.list().is_empty());
}

#[test]
fn claude_weekly_opus_limit_holds_back_only_opus_agents() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) =
        runtime(&blocks, "graph-a", &[("planner", Runtime::ClaudeCli, "opus"), ("idle", Runtime::ClaudeCli, "opus")]);
    let (b, b_ids) = runtime(
        &blocks,
        "graph-b",
        &[
            ("architect", Runtime::ClaudeCli, "claude-opus-5"),
            ("reviewer", Runtime::ClaudeCli, "sonnet"),
            ("helper", Runtime::ClaudeCli, ""),
            ("poet", Runtime::ClaudeCli, "fable"),
        ],
    );
    let now = local(12, 17, 9, 0, 0);
    a.user_message(a_ids[0], "plan".into()).unwrap();
    let job = start(&a, now);
    let rejected = json!({"type":"rate_limit_event","rate_limit_info":{
        "status":"rejected","rateLimitType":"seven_day_opus","resetsAt":now + 2 * 86400}});
    stream(&a, &job, &[rejected, failure(Runtime::ClaudeCli, "You've hit your limit")], now);
    let list = blocks.list();
    assert_eq!(list.len(), 1);
    assert_eq!(
        (list[0].runtime, list[0].scope, list[0].window),
        (Runtime::ClaudeCli, QuotaScope::Opus, QuotaWindow::Weekly)
    );

    for &id in &b_ids {
        b.user_message(id, "work".into()).unwrap();
    }
    let (architect, reviewer, helper, poet) = (b_ids[0], b_ids[1], b_ids[2], b_ids[3]);
    // An empty model is judged by the CLI's default model, which names no family.
    assert_eq!(ids(&b.collect_tick_at(now + 1)), vec![reviewer, helper, poet]);
    assert!(b.lock().nodes[&architect].held_by_block);
    // Who the block holds back, for the app: the one that hit it and the held one, not the others
    // (nor an Opus agent with nothing to do).
    let opus = super::BlockKey { runtime: Runtime::ClaudeCli, scope: QuotaScope::Opus };
    assert_eq!(super::held_agents(&a.lock(), now * 1000), vec![(opus, a_ids[0])]);
    assert_eq!(super::held_agents(&b.lock(), now * 1000), vec![(opus, architect)]);

    // The graph's default model is the model an agent with no model of its own uses.
    let mut g = b.lock().graph.clone();
    g.default_models.insert(Runtime::ClaudeCli, "opus".into());
    assert_eq!(super::model_family(&g, g.node(helper).unwrap(), None), Some(QuotaScope::Opus));
    assert_eq!(super::model_family(&g, g.node(poet).unwrap(), None), None);
    let mut codex = g.node(helper).unwrap().clone();
    codex.runtime = Runtime::CodexCli;
    assert_eq!(super::model_family(&Graph::default(), &codex, None), None, "Codex's default model");
}

// ---- 3. One agent tests the block when its time has come ----

#[test]
fn when_the_time_comes_one_agent_tests_first_and_its_success_lets_the_others_go() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    let held_api = wait_of(&t.a, t.api);
    let waiting_core = wait_of(&t.a, t.core);
    assert!(t.b.collect_tick_at(wake_secs - 1).is_empty(), "not before the block's time");
    // Graph B ticks first: its agent tests; graph A's agents (the one that hit the limit too) wait.
    let probe = t.b.collect_tick_at(wake_secs);
    assert_eq!(ids(&probe), vec![t.ui]);
    assert_eq!(t.blocks.list()[0].probing.as_ref().map(|p| (p.graph.as_str(), p.node)), Some(("graph-b", t.ui)));
    assert!(t.a.collect_tick_at(wake_secs).is_empty());
    assert!(t.a.collect_tick_at(wake_secs + 30).is_empty());
    assert_eq!(wait_of(&t.a, t.api), held_api, "a held agent's log and state stay as they are");
    assert_eq!(wait_of(&t.a, t.core), waiting_core, "its own time has passed, but the block comes first");
    assert_eq!(wake_lines(&t.a, t.api), 0);
    assert_eq!(wake_lines(&t.b, t.ui), 1);

    stream(&t.b, &probe[0], &success(Runtime::CodexCli), wake_secs + 1);
    assert!(t.blocks.list().is_empty(), "the probe got through");
    assert_eq!(ids(&t.a.collect_tick_at(wake_secs + 2)), vec![t.core, t.api]);
    assert_eq!(wake_lines(&t.a, t.api), 1, "one ♻ when released");
    assert_eq!(wake_lines(&t.a, t.core), 1);
}

#[test]
fn a_probe_that_hits_the_limit_again_records_the_new_time_and_held_agents_wait_for_it() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    let probe = t.b.collect_tick_at(wake_secs);
    assert_eq!(ids(&probe), vec![t.ui]);
    crate::quota::with_test_codex_quota(weekly_used_up(wake_secs), || {
        stream(&t.b, &probe[0], &[failure(Runtime::CodexCli, CODEX_LIMIT)], wake_secs)
    });
    let list = t.blocks.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].reset_ms, (wake_secs + 3 * 86400) * 1000, "recorded again with the new time");
    assert!(list[0].probing.is_none());
    assert_eq!(list[0].first_node, "dev-core", "who hit it first stays");
    let new_wake = list[0].wake_ms();
    assert!(t.b.collect_tick_at(wake_secs + 1).is_empty(), "the probe waits for its new time");
    // dev-core's own (failed) wait is over, so it may test, alone; held dev-api waits for the new time.
    assert_eq!(ids(&t.a.collect_tick_at(wake_secs + 1)), vec![t.core]);
    assert_eq!(t.a.lock().nodes[&t.api].quota_retry_at_ms, Some(new_wake), "a held agent follows the block");
    assert_eq!(t.b.lock().nodes[&t.ui].quota_retry_at_ms, Some(new_wake));
    assert_eq!(hold_lines(&t.a, t.api).len(), 1);
    assert_eq!(hold_lines(&t.b, t.ui).len(), 1, "the probe that failed doesn't log the block again");
}

#[test]
fn a_probe_that_ends_otherwise_or_is_stopped_passes_the_test_to_the_next_agent() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    let probe = t.b.collect_tick_at(wake_secs);
    assert_eq!(ids(&probe), vec![t.ui]);
    stream(&t.b, &probe[0], &[failure(Runtime::CodexCli, "Prompt is too long")], wake_secs);
    assert_eq!(t.blocks.list().len(), 1, "another error says nothing about the limit");
    assert!(t.blocks.list()[0].probing.is_none());

    let next = t.a.collect_tick_at(wake_secs + 1);
    assert_eq!(next.len(), 1, "one agent at a time");
    let prober = next[0].node.id;
    assert!(t.a.collect_tick_at(wake_secs + 2).is_empty());
    t.a.stop_node(prober);
    t.a.finish_turn(prober, next[0].turn_seq, TurnOutcome::default());
    assert!(t.blocks.list()[0].probing.is_none());
    let last = t.a.collect_tick_at(wake_secs + 3);
    assert_eq!(ids(&last), vec![if prober == t.core { t.api } else { t.core }]);
}

#[test]
fn retry_now_and_a_user_message_make_a_held_agent_test_at_once_and_log_the_block_once() {
    let t = blocked();
    let now = t.now;
    t.b.retry_quota_now(t.ui);
    assert_eq!(t.blocks.list().len(), 1, "the block stays");
    let probe = t.b.collect_tick_at(now + 2);
    assert_eq!(ids(&probe), vec![t.ui], "long before the block's time");
    assert!(t.a.collect_tick_at(now + 2).is_empty(), "the others still wait");
    crate::quota::with_test_codex_quota(weekly_used_up(now), || {
        stream(&t.b, &probe[0], &[failure(Runtime::CodexCli, CODEX_LIMIT)], now + 3)
    });
    assert!(t.b.collect_tick_at(now + 4).is_empty());
    assert_eq!(t.b.lock().nodes[&t.ui].status, Status::Error);

    t.b.user_message(t.ui, "please try".into()).unwrap();
    let probe = t.b.collect_tick_at(now + 5);
    assert_eq!(ids(&probe), vec![t.ui]);
    crate::quota::with_test_codex_quota(weekly_used_up(now), || {
        stream(&t.b, &probe[0], &[failure(Runtime::CodexCli, CODEX_LIMIT)], now + 6)
    });
    assert!(t.b.collect_tick_at(now + 7).is_empty());
    assert_eq!(t.blocks.list().len(), 1);
    // Asked again when no place is free: held again, and the block is still logged once.
    t.b.slots.set_limits(super::RuntimeLimits { codex: Some(1), ..Default::default() });
    let busy = t.b.slots.try_acquire(Runtime::CodexCli).unwrap();
    t.b.retry_quota_now(t.ui);
    assert!(t.b.collect_tick_at(now + 8).is_empty());
    assert!(t.b.lock().nodes[&t.ui].held_by_block);
    drop(busy);
    assert_eq!(hold_lines(&t.b, t.ui).len(), 1, "the block is logged once");
}

#[test]
fn a_success_anywhere_clears_the_block_and_everyone_starts_before_their_time() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) =
        runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, ""), ("dev-api", Runtime::CodexCli, "")]);
    let (b, b_ids) =
        runtime(&blocks, "graph-b", &[("dev-ui", Runtime::CodexCli, ""), ("dev-db", Runtime::CodexCli, "")]);
    let (core, api, ui, db) = (a_ids[0], a_ids[1], b_ids[0], b_ids[1]);
    let now = local(12, 17, 9, 0, 0);
    // dev-db's turn started before dev-core hit the limit.
    b.user_message(db, "db task".into()).unwrap();
    let running = start(&b, now);
    a.user_message(core, "core task".into()).unwrap();
    fail_on_weekly(&a, now);
    a.user_message(api, "api task".into()).unwrap();
    b.user_message(ui, "ui task".into()).unwrap();
    assert!(a.collect_tick_at(now + 1).is_empty() && b.collect_tick_at(now + 1).is_empty());
    assert!(a.lock().nodes[&api].held_by_block && b.lock().nodes[&ui].held_by_block);

    stream(&b, &running, &success(Runtime::CodexCli), now + 2);
    assert!(blocks.list().is_empty(), "the account works again");
    assert_eq!(ids(&b.collect_tick_at(now + 3)), vec![ui]);
    // dev-core failed and waits for its own time days away: it starts now too.
    assert_eq!(ids(&a.collect_tick_at(now + 3)), vec![core, api]);
    assert_eq!((wake_lines(&a, core), wake_lines(&a, api), wake_lines(&b, ui)), (1, 1, 1));
}

#[test]
fn no_free_place_means_no_probe_and_a_paused_graph_never_probes() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    t.a.lock().paused = true;
    t.b.slots.set_limits(super::RuntimeLimits { codex: Some(1), ..Default::default() });
    let busy = t.b.slots.try_acquire(Runtime::CodexCli).unwrap();
    assert!(t.b.collect_tick_at(wake_secs).is_empty());
    assert!(t.a.collect_tick_at(wake_secs).is_empty());
    assert!(t.blocks.list()[0].probing.is_none(), "nobody took the test");
    drop(busy);
    assert_eq!(ids(&t.b.collect_tick_at(wake_secs + 1)), vec![t.ui]);
}

#[test]
fn a_probe_that_runs_two_minutes_clears_the_block() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    let t0 = Instant::now();
    let probe = t.b.collect_tick_with(t0, wake_secs);
    assert_eq!(ids(&probe), vec![t.ui]);
    t.b.collect_tick_with(t0 + Duration::from_secs(60), wake_secs + 60);
    assert_eq!(t.blocks.list().len(), 1, "not yet");
    t.b.collect_tick_with(t0 + Duration::from_secs(121), wake_secs + 121);
    assert!(t.blocks.list().is_empty());
    assert_eq!(ids(&t.a.collect_tick_at(wake_secs + 122)), vec![t.core, t.api]);
}

#[test]
fn a_probe_whose_model_answers_clears_the_block_even_if_the_turn_then_fails() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    let probe = t.b.collect_tick_at(wake_secs);
    assert_eq!(ids(&probe), vec![t.ui]);
    let answered = json!({"type":"item.completed","item":{"type":"agent_message","text":"Looking at the layout"}});
    stream(&t.b, &probe[0], &[answered, failure(Runtime::CodexCli, "Prompt is too long")], wake_secs);
    assert!(t.blocks.list().is_empty());
    assert_eq!(ids(&t.a.collect_tick_at(wake_secs + 1)), vec![t.core, t.api]);
}

/// Claude Code writes its own text when a limit stops a turn (a `<synthetic>` model, no tokens):
/// that is no answer from the model, so a probe that reads it has not got past the limit.
#[test]
fn claudes_own_limit_text_is_not_a_probe_getting_through() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) = runtime(&blocks, "graph-a", &[("writer", Runtime::ClaudeCli, "")]);
    let writer = a_ids[0];
    let now = local(12, 17, 9, 0, 0);
    let claude = super::BlockKey { runtime: Runtime::ClaudeCli, scope: QuotaScope::Account };
    blocks.record(claude, (now - 60) * 1000, QuotaWindow::FiveHour, "planner", "graph-b", (now - 3600) * 1000);
    a.user_message(writer, "write the notes".into()).unwrap();
    let job = start(&a, now);
    assert_eq!(a.lock().nodes[&writer].probe, Some(claude), "it tests the block");

    let text = "You've hit your 5-hour limit · resets 2:30am (Asia/Seoul)";
    let synthetic = json!({"type":"assistant","error":"rate_limit","message":{"model":"<synthetic>","role":"assistant",
        "content":[{"type":"text","text":text}],"usage":{"input_tokens":0,"output_tokens":0}}});
    let events = super::cli::parse_claude(&synthetic);
    let mut out = TurnOutcome::default();
    assert!(a.apply_turn_events(writer, job.turn_seq, events, &mut out, &mut Instant::now()));
    assert_eq!(blocks.list().len(), 1, "the limit is still on");
    assert_eq!(a.lock().nodes[&writer].probe, Some(claude), "still testing");
    assert!(a.lock().nodes[&writer].log.iter().any(|e| e.kind == LogKind::Assistant && e.text == text), "logged");

    // The model's own words do get it through.
    let answer = json!({"type":"assistant","message":{"model":"claude-sonnet-5","role":"assistant",
        "content":[{"type":"text","text":"Writing the notes"}]}});
    assert!(a.apply_turn_events(
        writer,
        job.turn_seq,
        super::cli::parse_claude(&answer),
        &mut out,
        &mut Instant::now()
    ));
    assert!(blocks.list().is_empty());
}

/// A Codex lead that waits for all replies, and its two Codex workers, in graph "graph-a".
fn wait_all_team(blocks: &Arc<RuntimeBlocks>) -> (AgentRuntime, u64, u64, u64) {
    let mut g = Graph::default();
    let mut add = |name: &str| {
        let id = g.add_agent(Runtime::CodexCli, 0., 0.);
        let n = g.node_mut(id).unwrap();
        n.name = name.to_string();
        n.timeout_min = 10_000;
        n.max_turn_wall_min = 10_000;
        id
    };
    let (lead, w1, w2) = (add("lead"), add("w1"), add("w2"));
    g.node_mut(lead).unwrap().wait_all_replies = true;
    g.add_edge(lead, w1).unwrap();
    g.add_edge(lead, w2).unwrap();
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "graph-a");
    rt.sync_graph(&g);
    (rt, lead, w1, w2)
}

#[test]
fn a_wait_all_leader_with_only_held_replies_leaves_the_probe_to_an_agent_that_can_start() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (rt, lead, w1, w2) = wait_all_team(&blocks);
    let now = local(12, 17, 9, 0, 0);
    rt.user_message(lead, "the task".into()).unwrap();
    let job = start(&rt, now);
    rt.tool_send(lead, "w1", "part 1").unwrap();
    rt.tool_send(lead, "w2", "part 2").unwrap();
    stream(&rt, &job, &success(Runtime::CodexCli), now);
    let jobs = rt.collect_tick_at(now + 1);
    assert_eq!(ids(&jobs), vec![w1, w2]);
    let job = |id: u64| jobs.iter().find(|j| j.node.id == id).unwrap();
    stream(&rt, job(w1), &success(Runtime::CodexCli), now + 2);
    crate::quota::with_test_codex_quota(weekly_used_up(now + 2), || {
        stream(&rt, job(w2), &[failure(Runtime::CodexCli, CODEX_LIMIT)], now + 2)
    });
    assert_eq!(blocks.list().len(), 1);
    assert!(rt.collect_tick_at(now + 3).is_empty());
    // lead's only mail is w1's reply, held back until w2 answers too.
    assert_eq!(rt.lock().nodes[&lead].inbox.len(), 1);

    let wake = blocks.list()[0].wake_ms() / 1000;
    let lead_log = rt.lock().nodes[&lead].log.len();
    let started: Vec<_> = (0..5).flat_map(|i| rt.collect_tick_at(wake + i)).collect();
    assert_eq!(ids(&started), vec![w2], "the agent that failed tests the block");
    assert_eq!(wake_lines(&rt, lead), 0, "no ♻ for a turn that never starts");
    assert_eq!(rt.lock().nodes[&lead].log.len(), lead_log, "nothing written every tick");
    assert_eq!(wake_lines(&rt, w2), 1);
}

#[test]
fn deleting_the_probe_lets_the_next_agent_test() {
    let t = blocked();
    let wake_secs = t.wake / 1000;
    assert_eq!(ids(&t.b.collect_tick_at(wake_secs)), vec![t.ui]);
    let mut g = t.b.lock().graph.clone();
    g.nodes.retain(|n| n.id != t.ui);
    t.b.sync_graph(&g);
    assert!(t.blocks.list()[0].probing.is_none());
    assert_eq!(t.a.collect_tick_at(wake_secs + 1).len(), 1);
}

#[test]
fn another_failure_never_brings_a_block_forward_but_its_probe_failing_again_sets_the_new_time() {
    let blocks = RuntimeBlocks::default();
    let codex = super::BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    let now = local(12, 17, 9, 0, 0) * 1000;
    let weekly = now + 3 * 86_400_000;
    blocks.record(codex, weekly, QuotaWindow::Weekly, "dev-core", "graph-a", now);
    // A turn that started before saw only its 5-hour window run out.
    blocks.record(codex, now + 3_600_000, QuotaWindow::FiveHour, "dev-ui", "graph-b", now + 1000);
    let b = &blocks.list()[0];
    assert_eq!((b.reset_ms, b.window, b.observed_ms), (weekly, QuotaWindow::Weekly, now));
    // A later reset moves it on, and it is still the same limit.
    blocks.record(codex, weekly + 60_000, QuotaWindow::Weekly, "dev-ui", "graph-b", now + 2000);
    assert_eq!((blocks.list()[0].reset_ms, blocks.list()[0].observed_ms), (weekly + 60_000, now));

    let me = super::Prober { graph: "graph-b".into(), node: 4 };
    assert!(blocks.try_probe(codex, &me));
    let other = super::Prober { graph: "graph-b".into(), node: 5 };
    blocks.record_by(codex, now + 3_600_000, QuotaWindow::FiveHour, "dev-db", "graph-b", now + 3000, Some(&other));
    assert_eq!(blocks.list()[0].reset_ms, weekly + 60_000, "not the probe");
    blocks.record_by(codex, now + 3_600_000, QuotaWindow::FiveHour, "dev-ui", "graph-b", now + 4000, Some(&me));
    let b = &blocks.list()[0];
    // Its time is the new one; before the block's time it is still the same block.
    assert_eq!((b.reset_ms, b.window, b.observed_ms), (now + 3_600_000, QuotaWindow::FiveHour, now));
    assert_eq!(b.first_node, "dev-core");
}

/// The CLI a turn ran, not the one the agent was switched to while it ran, says whose limit it hit
/// or whose limit is over.
#[test]
fn a_turn_records_and_clears_the_block_of_the_cli_it_ran() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) =
        runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, ""), ("dev-api", Runtime::CodexCli, "")]);
    let (core, api) = (a_ids[0], a_ids[1]);
    let now = local(12, 17, 9, 0, 0);
    let to_claude = |id: u64| {
        let mut g = a.lock().graph.clone();
        g.node_mut(id).unwrap().runtime = Runtime::ClaudeCli;
        a.sync_graph(&g);
    };
    a.user_message(core, "core task".into()).unwrap();
    let job = start(&a, now);
    to_claude(core);
    crate::quota::with_test_codex_quota(weekly_used_up(now), || {
        stream(&a, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], now)
    });
    let list = blocks.list();
    assert_eq!(
        list.iter().map(|b| (b.runtime, b.window)).collect::<Vec<_>>(),
        [(Runtime::CodexCli, QuotaWindow::Weekly)]
    );

    a.user_message(api, "api task".into()).unwrap();
    // dev-api tests the block with a Codex turn; it is a Claude agent when the turn succeeds.
    // dev-core, a Claude agent now, also starts again at its own time.
    let jobs = a.collect_tick_at(list[0].wake_ms() / 1000);
    assert_eq!(ids(&jobs), vec![core, api]);
    let probe = jobs.into_iter().find(|j| j.node.id == api).unwrap();
    to_claude(api);
    // Not as the probe: as any turn of that account.
    a.lock().nodes.get_mut(&api).unwrap().probe = None;
    stream(&a, &probe, &[json!({"type":"turn.completed"})], list[0].wake_ms() / 1000);
    assert!(blocks.list().is_empty(), "the Codex account works");
}

/// When an agent stops waiting for a limit without a turn of its own (its work was taken back, or
/// the block went), a later limit is a new one: it is not "long" from the start.
#[test]
fn a_wait_that_ends_forgets_when_it_began() {
    let t = blocked();
    let api_request = t.a.lock().requests.values().find(|r| r.to == t.api).unwrap().id;
    let ui_request = t.b.lock().requests.values().find(|r| r.to == t.ui).unwrap().id;
    assert!(t.a.lock().nodes[&t.api].quota_since_ms.is_some());
    t.a.cancel_queued(api_request).unwrap();
    assert!(t.a.collect_tick_at(t.now + 2).is_empty());
    assert_eq!(t.a.lock().nodes[&t.api].quota_since_ms, None, "its work was taken back");

    t.blocks.clear_covering(Runtime::CodexCli, None);
    let job = t.b.collect_tick_at(t.now + 3);
    assert_eq!(ids(&job), vec![t.ui]);
    assert_eq!(t.b.lock().nodes[&t.ui].quota_since_ms, None, "the block went");
    assert!(t.b.lock().requests[&ui_request].open);
}

/// An agent that failed without a known reset, while a known block covers it, waits for the
/// block's time instead of testing it again and again on its own short backoff.
#[test]
fn a_backoff_wait_under_a_known_block_follows_the_block() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) = runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, "")]);
    let core = a_ids[0];
    let now = local(12, 17, 9, 0, 0);
    a.user_message(core, "core task".into()).unwrap();
    let job = start(&a, now);
    let codex = super::BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    blocks.record(codex, (now + 3 * 86_400) * 1000, QuotaWindow::Weekly, "dev-ui", "graph-b", now * 1000);
    crate::quota::with_test_codex_quota(AccountQuota::default(), || {
        stream(&a, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], now)
    });
    assert_eq!(a.lock().nodes[&core].quota_retry_at_ms, Some((now + 120) * 1000), "its own backoff");
    for secs in [121, 600, 3600] {
        assert!(a.collect_tick_at(now + secs).is_empty(), "no test before the block's time ({secs}s)");
    }
    let wake = blocks.list()[0].wake_ms();
    assert_eq!(a.lock().nodes[&core].quota_retry_at_ms, Some(wake));
    assert_eq!(ids(&a.collect_tick_at(wake / 1000)), vec![core]);
}

// ---- 4. Restart ----

#[test]
fn blocks_are_saved_without_their_probe_and_passed_ones_are_dropped_when_read() {
    let dir = std::env::temp_dir().join(format!("aig-blocks-{}", super::new_token()));
    let file = dir.join(super::BLOCKS_FILE);
    let now = local(12, 17, 9, 0, 0) * 1000;
    let blocks = RuntimeBlocks::open(file.clone(), now);
    assert!(blocks.list().is_empty(), "no file yet");
    let codex = super::BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    let opus = super::BlockKey { runtime: Runtime::ClaudeCli, scope: QuotaScope::Opus };
    blocks.record(codex, now + 86_400_000, QuotaWindow::Weekly, "dev-core", "graph-a", now);
    blocks.record(opus, now + 3_600_000, QuotaWindow::Weekly, "planner", "graph-b", now);
    assert!(blocks.try_probe(codex, &super::Prober { graph: "graph-a".into(), node: 4 }));
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("probing") && saved.contains("\"weekly\"") && saved.contains("\"opus\""), "{saved}");

    let again = RuntimeBlocks::open(file.clone(), now + 2 * 3_600_000);
    let list = again.list();
    assert_eq!(list.len(), 1, "the Opus block's time has passed");
    assert_eq!((list[0].key(), list[0].reset_ms, list[0].probing.clone()), (codex, now + 86_400_000, None));
    assert_eq!(
        (list[0].first_node.as_str(), list[0].graph.as_str(), list[0].observed_ms),
        ("dev-core", "graph-a", now)
    );
    assert!(!std::fs::read_to_string(&file).unwrap().contains("planner"), "dropped from the file too");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn restored_quota_waits_count_as_retrying_and_a_held_request_stays_unstarted() {
    let t = blocked();
    let (core_known, core_since) = {
        let s = t.a.lock();
        (s.nodes[&t.core].quota_known, s.nodes[&t.core].quota_since_ms)
    };
    assert!(core_known);
    assert_eq!(core_since, Some(t.now * 1000));
    let api_request = t.a.lock().requests.values().find(|r| r.to == t.api).unwrap().id;
    let again = restarted(&t.a);
    let s = again.lock();
    let core = &s.nodes[&t.core];
    assert_eq!(core.retry, Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: t.wake }));
    assert_eq!((core.status, core.quota_known, core.quota_since_ms), (Status::Error, true, core_since));
    assert!(core.resumed && !core.held_by_block);
    let api = &s.nodes[&t.api];
    assert!(api.held_by_block);
    assert_eq!(api.retry.map(|r| r.kind), Some(FailureKind::Quota), "retrying, not an error");
    assert!(api.quota_known && !api.resumed);
    assert!(s.requests[&api_request].open && s.requests[&api_request].started_ms.is_none());
    assert_eq!(s.nodes.values().filter(|n| n.status == Status::Error && n.retry.is_none()).count(), 0);
}

/// `rt` (graph `graph`) after a restart, with the backend's blocks.
fn restarted_with(rt: &AgentRuntime, blocks: &Arc<RuntimeBlocks>, graph: &str) -> AgentRuntime {
    let g = rt.lock().graph.clone();
    let saved = serde_json::to_vec(&rt.snapshot(&g)).unwrap();
    let again = AgentRuntime::inert();
    again.share_blocks(blocks.clone(), graph);
    again.resume_project(&serde_json::from_slice(&saved).unwrap(), true);
    again
}

#[test]
fn after_a_restart_the_agent_that_hit_the_limit_still_starts_when_the_block_is_cleared() {
    let t = blocked();
    let again = restarted_with(&t.a, &t.blocks, "graph-a");
    assert!(again.collect_tick_at(t.now + 1).is_empty(), "still blocked");
    t.blocks.clear_covering(Runtime::CodexCli, None);
    assert_eq!(ids(&again.collect_tick_at(t.now + 2)), vec![t.core, t.api], "not days later at its own time");
}

#[test]
fn a_restored_backoff_wait_does_not_know_its_time() {
    let blocks = Arc::<RuntimeBlocks>::default();
    let (a, a_ids) = runtime(&blocks, "graph-a", &[("dev-core", Runtime::CodexCli, "")]);
    let now = local(12, 17, 9, 0, 0);
    a.user_message(a_ids[0], "core task".into()).unwrap();
    let job = start(&a, now);
    crate::quota::with_test_codex_quota(AccountQuota::default(), || {
        stream(&a, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], now)
    });
    let again = restarted(&a);
    let s = again.lock();
    let n = &s.nodes[&a_ids[0]];
    assert!(n.retry.is_some() && !n.quota_known && n.quota_since_ms == Some(now * 1000));
}

/// Blocks are read before any graph loads: a restored request to a blocked CLI starts no turn.
#[test]
fn the_backend_reads_its_blocks_before_it_resumes_any_graph() {
    use crate::daemon::{Hub, Settings};
    use crate::store::{Store, StoreIndex};

    let dir = std::env::temp_dir().join(format!("aig-hub-blocks-{}", super::new_token()));
    let store = Store::in_dir(dir.clone());
    let name = format!("blocked-{}", super::new_token());
    // Should the block be missed, this stand-in answers at once and closes the request.
    let fake = dir.join("codex");
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            &fake,
            "#!/bin/sh\ncat > /dev/null\necho '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}'\necho '{\"type\":\"turn.completed\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    super::scheduler::TEST_LAUNCHERS.lock().unwrap().push((name.clone(), fake));
    let mut graph = Graph::default();
    let node = graph.add_agent(Runtime::CodexCli, 0., 0.);
    graph.node_mut(node).unwrap().name = name;
    graph.node_mut(node).unwrap().workdir = dir.display().to_string();
    let seed = AgentRuntime::inert();
    seed.sync_graph(&graph);
    let request = seed.user_message(node, "task".into()).unwrap().request_id;
    let project = seed.snapshot(&graph);
    let meta = store.create_graph(&mut StoreIndex::default(), "", "blocked", &project).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        serde_json::to_vec(&Settings { auto_resume: true, ..Default::default() }).unwrap(),
    )
    .unwrap();
    let saved = RuntimeBlocks::open(dir.join(super::BLOCKS_FILE), 0);
    let reset = chrono::Utc::now().timestamp_millis() + 86_400_000;
    let key = super::BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    saved.record(key, reset, QuotaWindow::Weekly, "dev-core", "elsewhere", reset - 86_400_000);
    drop(saved);

    let hub = Hub::open(Store::in_dir(dir.clone())).unwrap();
    assert_eq!(hub.blocks().list().len(), 1);
    let g = hub.graph(&meta.id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !g.rt.lock().nodes[&node].held_by_block {
        assert!(Instant::now() < deadline, "the restored request was not held: {:?}", g.rt.lock().nodes[&node].status);
        std::thread::sleep(Duration::from_millis(20));
    }
    // A few more ticks: still nothing started.
    std::thread::sleep(Duration::from_millis(400));
    {
        let s = g.rt.lock();
        assert!(s.requests[&request].open && s.requests[&request].started_ms.is_none());
        assert_eq!(s.nodes[&node].turns, 0);
    }
    hub.shutdown();
    std::fs::remove_dir_all(dir).ok();
}
