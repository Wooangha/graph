//! The stand-in run's engine (`docs/quota-routing-spec.md` 5.3, 7; 11 stage 2 checks 1, 3–6),
//! with fake CLIs only.

use std::sync::Arc;

use serde_json::{Value, json};

use super::resume_tests::{failure, restarted, stream, success};
use super::scheduler::TurnJob;
use super::standin::{Readiness, ReadySource};
use super::{AgentRuntime, BlockKey, LogKind, Party, RuntimeBlocks};
use crate::model::{AgentStandin, Graph, LongBlock, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

const DAY: i64 = 86_400;

/// A graph of `agents` whose limits are shared through `blocks`; every CLI is installed and
/// logged in.
struct T {
    blocks: Arc<RuntimeBlocks>,
    rt: AgentRuntime,
    ids: Vec<u64>,
    now: i64,
}

fn graph(mode: LongBlock, agents: &[(&str, Runtime)]) -> T {
    graph_with(mode, agents, |_| {})
}

fn graph_with(mode: LongBlock, agents: &[(&str, Runtime)], edit: impl FnOnce(&mut Graph)) -> T {
    let blocks = Arc::<RuntimeBlocks>::default();
    let mut g = Graph::default();
    g.limits.long_block = mode;
    let ids = agents
        .iter()
        .map(|(name, runtime)| {
            let id = g.add_agent(*runtime, 0., 0.);
            let n = g.node_mut(id).unwrap();
            n.name = name.to_string();
            n.timeout_min = 10_000;
            n.max_turn_wall_min = 10_000;
            id
        })
        .collect();
    edit(&mut g);
    let rt = AgentRuntime::inert();
    rt.share_blocks(blocks.clone(), "g");
    rt.sync_graph(&g);
    rt.lock().ready = ReadySource::fixed(Runtime::ALL.map(|r| (r, Readiness::READY)));
    T { blocks, rt, ids, now: chrono::Utc::now().timestamp() }
}

impl T {
    /// A limit of `runtime`'s account that resets `secs` from now.
    fn block(&self, runtime: Runtime, secs: i64) {
        let key = BlockKey { runtime, scope: QuotaScope::Account };
        self.blocks.record(key, (self.now + secs) * 1000, QuotaWindow::Weekly, "dev-core", "g", self.now * 1000);
    }

    fn lift(&self, runtime: Runtime) {
        assert!(self.blocks.clear_covering(runtime, None));
    }

    fn send(&self, node: u64, text: &str) -> u64 {
        self.rt.user_message(node, text.into()).unwrap().request_id
    }

    /// The turns a few ticks at `at` start (the first tick holds an agent, the next stands in).
    fn ticks(&self, at: i64) -> Vec<TurnJob> {
        for _ in 0..3 {
            let jobs = self.rt.collect_tick_at(at);
            if !jobs.is_empty() {
                return jobs;
            }
        }
        Vec::new()
    }

    fn turn(&self, at: i64) -> TurnJob {
        let mut jobs = self.ticks(at);
        assert_eq!(jobs.len(), 1, "one turn");
        jobs.remove(0)
    }

    fn standin(&self, node: u64) -> Option<super::Standin> {
        self.rt.lock().nodes[&node].standin.clone()
    }

    fn has_line(&self, node: u64, start: &str) -> bool {
        self.rt.lock().nodes[&node].log.iter().any(|e| e.kind == LogKind::System && e.text.starts_with(start))
    }
}

/// A Claude turn that starts session `session` and costs `cost` in all so far.
fn claude_turn(session: &str, cost: f64) -> Vec<Value> {
    vec![
        json!({"type":"system","subtype":"init","session_id":session}),
        json!({"type":"result","is_error":false,"result":"done","session_id":session,"total_cost_usd":cost,"usage":{"input_tokens":10,"output_tokens":5}}),
    ]
}

// ---- 1. Ask, stand in or wait; a short limit is waited out ----

#[test]
fn stand_in_mode_starts_at_once_on_a_long_limit_and_waits_out_a_short_one() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "build the parser");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    assert!(t.has_line(core, "↪ Claude로 대신 실행을 시작했어요 (Codex 주간 한도, "));
    let st = t.standin(core).unwrap();
    assert_eq!(
        (st.runtime, st.block.runtime, st.block.window, st.block.shared),
        (Runtime::ClaudeCli, Runtime::CodexCli, QuotaWindow::Weekly, true)
    );
    // It works: its wait no longer stops a deadline clock.
    let s = t.rt.lock();
    assert!(s.nodes[&core].quota_retry_at_ms.is_none() && !s.nodes[&core].held_by_block);
    drop(s);

    let short = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    short.block(Runtime::CodexCli, 30 * 60);
    short.send(short.ids[0], "task");
    assert!(short.ticks(short.now).is_empty(), "a short limit is waited out");
    assert!(short.standin(short.ids[0]).is_none());
    assert!(short.rt.lock().nodes[&short.ids[0]].held_by_block);
}

#[test]
fn ask_and_wait_start_nothing_and_the_button_stands_in_for_whom_it_may() {
    for mode in [LongBlock::Ask, LongBlock::Wait] {
        let t = graph(mode, &[("dev-core", Runtime::CodexCli)]);
        t.block(Runtime::CodexCli, 3 * DAY);
        t.send(t.ids[0], "task");
        assert!(t.ticks(t.now).is_empty(), "{mode:?}");
        assert!(t.standin(t.ids[0]).is_none(), "{mode:?}");
    }

    let t = graph_with(
        LongBlock::Ask,
        &[("dev-core", Runtime::CodexCli), ("dev-api", Runtime::CodexCli), ("writer", Runtime::ClaudeCli)],
        |g| g.nodes[1].standin = AgentStandin::Never,
    );
    let (core, api, writer) = (t.ids[0], t.ids[1], t.ids[2]);
    assert_eq!(t.rt.standin_on(core).unwrap_err(), "한도로 기다리는 중이 아니에요");
    t.block(Runtime::CodexCli, 3 * DAY);
    for id in [core, api, writer] {
        t.send(id, "task");
    }
    let jobs = t.ticks(t.now);
    assert_eq!(jobs.iter().map(|j| j.node.id).collect::<Vec<_>>(), [writer]);
    assert!(t.rt.collect_tick_at(t.now).is_empty());
    assert_eq!(
        t.rt.standin_on(api).unwrap_err(),
        "Claude로 대신할 수 없어요: 이 에이전트는 대신하지 않도록 설정돼 있어요"
    );
    // The inbox item's button: everyone that block holds, but those that may not.
    let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    assert_eq!(t.rt.standin_block(key), (1, 1));
    assert_eq!(t.standin(core).map(|st| st.runtime), Some(Runtime::ClaudeCli));
    assert!(t.standin(api).is_none());
    let job = t.turn(t.now);
    assert_eq!((job.node.id, job.node.runtime), (core, Runtime::ClaudeCli));
    // Pressed again: it already stands in.
    assert_eq!(t.rt.standin_on(core), Ok(Some(Runtime::ClaudeCli)));
}

/// A turn still running on its own CLI (the limit's probe) ends there first: what it ends with
/// is that CLI's, not the stand-in's.
#[test]
fn the_button_waits_for_a_running_turn_to_end() {
    let t = graph(LongBlock::Ask, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    assert!(t.ticks(t.now).is_empty());
    t.rt.lock().nodes.get_mut(&core).unwrap().status = super::Status::Running;
    assert_eq!(t.rt.standin_on(core).unwrap_err(), "지금 도는 턴이 끝난 뒤에 대신할 수 있어요");
    let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    assert_eq!(t.rt.standin_block(key), (0, 0), "a running agent is not one the block holds");
    assert!(t.standin(core).is_none());
    t.rt.lock().nodes.get_mut(&core).unwrap().status = super::Status::Error;
    assert_eq!(t.rt.standin_on(core), Ok(Some(Runtime::ClaudeCli)));
}

// ---- 3. The handover, a session of its own, saved ----

#[test]
fn the_first_turn_is_handed_over_and_the_run_keeps_its_own_session_and_cost() {
    let t = graph_with(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)], |g| {
        g.default_models.insert(Runtime::ClaudeCli, "claude-sonnet-test".into());
    });
    let core = t.ids[0];
    let r = t.send(core, "build the parser");
    {
        // What it did on Codex before the limit.
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&core).unwrap();
        n.session_id = Some("codex-own".into());
        n.first_turn_done = true;
        n.push_log(LogKind::Tool, "Bash(cargo test)");
        n.push_log(LogKind::Assistant, "테스트를 돌렸어요");
        for e in n.log.iter_mut().rev().take(2) {
            e.turn_id = Some(1);
            e.turn_req = Some(r);
        }
        n.turn_seq = 1;
    }
    t.block(Runtime::CodexCli, 3 * DAY);
    let job = t.turn(t.now);
    assert_eq!((job.node.runtime, job.node.model.as_str()), (Runtime::ClaudeCli, "claude-sonnet-test"));
    assert_eq!((job.session.as_deref(), job.first_turn), (None, true));
    let prompt = &job.prompt;
    assert!(prompt.starts_with("You are dev-core. Your usual runtime (Codex) hit its weekly limit until "), "{prompt}");
    assert!(prompt.contains(", so you run on Claude until then. You don't have your earlier conversation. Work from the request, the files in your folder, and this summary of request"), "{prompt}");
    assert!(
        prompt.contains(&format!("request {r} so far:\n- Bash(cargo test)\nLast message: 테스트를 돌렸어요\n\n")),
        "{prompt}"
    );
    assert!(prompt.contains("build the parser"));
    stream(&t.rt, &job, &claude_turn("claude-1", 0.5), t.now);

    let check = |rt: &AgentRuntime| {
        let s = rt.lock();
        let n = &s.nodes[&core];
        assert_eq!(n.session_id.as_deref(), Some("codex-own"), "its own session stays");
        assert!(n.claude_cost.is_none());
        let st = n.standin.as_ref().unwrap();
        assert_eq!(st.session_id.as_deref(), Some("claude-1"));
        let cost = st.claude_cost.as_ref().map(|c| (c.session_id.as_str(), c.total_cost_usd));
        assert_eq!(cost, Some(("claude-1", Some(0.5))));
        assert_eq!(st.requests, [r]);
        assert!(st.handed_over);
        let claude = &n.usage_by_runtime[&Runtime::ClaudeCli];
        assert_eq!((claude.turns, claude.usage.input_tokens, claude.usage.output_tokens), (1, 10, 5));
    };
    check(&t.rt);
    let again = restarted(&t.rt);
    // The backend's blocks outlive a restart too (`runtime-blocks.json`).
    again.share_blocks(t.blocks.clone(), "g");
    again.lock().ready = ReadySource::fixed(Runtime::ALL.map(|r| (r, Readiness::READY)));
    check(&again);

    // The next turn goes on in the stand-in session, told nothing again.
    let next = T { blocks: t.blocks.clone(), rt: again, ids: t.ids.clone(), now: t.now };
    next.send(core, "and the docs");
    let job = next.turn(next.now);
    assert_eq!(
        (job.node.runtime, job.session.as_deref(), job.first_turn),
        (Runtime::ClaudeCli, Some("claude-1"), false)
    );
    assert!(!job.prompt.contains("You are dev-core"), "{}", job.prompt);
}

#[test]
fn a_failed_first_turn_is_handed_over_again() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    assert!(job.prompt.starts_with("You are dev-core."));
    stream(&t.rt, &job, &[failure(Runtime::ClaudeCli, "boom")], t.now);
    assert!(!t.standin(core).unwrap().handed_over);
    t.send(core, "again");
    let job = t.turn(t.now);
    assert!(job.prompt.starts_with("You are dev-core."), "{}", job.prompt);
}

// ---- 4. The way back ----

#[test]
fn when_the_limit_is_over_the_run_finishes_its_request_and_new_work_goes_back_once_told() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli), ("helper", Runtime::ClaudeCli)]);
    let (core, helper) = (t.ids[0], t.ids[1]);
    t.rt.lock().nodes.get_mut(&core).unwrap().session_id = Some("codex-own".into());
    t.block(Runtime::CodexCli, 3 * DAY);
    let r1 = t.send(core, "first");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    // It asks the helper something and ends its turn waiting.
    let child = {
        let mut s = t.rt.lock();
        let child = s.new_request(Party::Node(core), helper, "help".into(), Some(r1));
        s.nodes.get_mut(&helper).unwrap().inbox.clear();
        child
    };
    stream(&t.rt, &job, &claude_turn("claude-1", 0.1), t.now);
    assert!(t.rt.lock().requests[&r1].open);

    // The limit is over; new work comes before the helper's answer.
    t.lift(Runtime::CodexCli);
    t.send(core, "second");
    t.rt.lock().deliver_reply(child, "도왔어요".into(), false);
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli, "the request it works on is finished by it");
    assert!(job.prompt.contains("도왔어요"), "{}", job.prompt);
    stream(&t.rt, &job, &claude_turn("claude-1", 0.2), t.now);
    assert!(!t.rt.lock().requests[&r1].open);

    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli, "new work goes back");
    assert_eq!(job.session.as_deref(), Some("codex-own"));
    let back = format!("While Codex was limited you ran on Claude and handled requests {r1}. Summary: ");
    assert!(job.prompt.starts_with(&back), "{}", job.prompt);
    assert!(job.prompt.contains("second"));
    assert!(t.standin(core).is_none());
    assert!(t.has_line(core, "↩ Codex 한도가 풀려서 돌아왔어요"));
    // A failed turn is told again; then never again.
    stream(&t.rt, &job, &[failure(Runtime::CodexCli, "boom")], t.now);
    t.send(core, "third");
    let job = t.turn(t.now);
    assert!(job.prompt.starts_with(&back), "{}", job.prompt);
    stream(&t.rt, &job, &success(Runtime::CodexCli), t.now);
    t.send(core, "fourth");
    assert!(!t.turn(t.now).prompt.contains("While Codex was limited"));
}

#[test]
fn an_agent_on_claude_is_told_too_when_it_is_back() {
    let t = graph(LongBlock::StandIn, &[("writer", Runtime::ClaudeCli)]);
    let writer = t.ids[0];
    t.block(Runtime::ClaudeCli, 3 * DAY);
    let r = t.send(writer, "write");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    stream(&t.rt, &job, &success(Runtime::CodexCli), t.now);
    t.lift(Runtime::ClaudeCli);
    t.send(writer, "more");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    let back = format!("While Claude was limited you ran on Codex and handled requests {r}. Summary: ");
    assert!(job.prompt.starts_with(&back), "{}", job.prompt);
}

// ---- 5. When the stand-in is held back too ----

/// dev-core (Codex) stands in on Claude, finished a request there, and then Claude's account hits
/// its limit too, resetting `claude_secs` from now; another request comes.
fn claude_too(mode: LongBlock, own: AgentStandin, claude_secs: i64) -> T {
    let t = graph_with(mode, &[("dev-core", Runtime::CodexCli)], |g| g.nodes[0].standin = own);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "first");
    if mode != LongBlock::StandIn {
        assert!(t.ticks(t.now).is_empty());
        assert_eq!(t.rt.standin_on(core), Ok(Some(Runtime::ClaudeCli)));
    }
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    t.block(Runtime::ClaudeCli, claude_secs);
    t.send(core, "second");
    t
}

#[test]
fn stand_in_mode_moves_on_to_the_next_cli_with_what_was_done() {
    let t = claude_too(LongBlock::StandIn, AgentStandin::Graph, 3 * DAY);
    let core = t.ids[0];
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::Agy);
    assert!(t.has_line(core, "↪ Antigravity로 대신 실행을 시작했어요 (Codex 주간 한도, "));
    let st = t.standin(core).unwrap();
    assert_eq!((st.runtime, st.requests.len()), (Runtime::Agy, 2), "the first, and the one it takes now");
    assert!(job.prompt.starts_with("You are dev-core."), "the new CLI is handed over: {}", job.prompt);
}

#[test]
fn ask_mode_stops_the_run_and_waits_for_its_own_limit() {
    let t = claude_too(LongBlock::Ask, AgentStandin::Graph, 3 * DAY);
    let core = t.ids[0];
    assert!(t.ticks(t.now).is_empty());
    assert!(t.standin(core).is_none());
    assert!(t.has_line(core, "↩ Claude도 한도에 걸렸어요. Codex 한도가 풀리면 이어서 해요"));
    assert!(t.rt.lock().nodes[&core].held_by_block, "held by its own CLI's block again");
    // The button again: Claude may not, Antigravity may.
    assert_eq!(t.rt.standin_on(core), Ok(Some(Runtime::Agy)));
}

#[test]
fn with_nothing_else_it_waits_for_whichever_limit_is_over_first() {
    // Claude's is over first: the run goes on there.
    let t = claude_too(LongBlock::StandIn, AgentStandin::Use(Runtime::ClaudeCli), 2 * 3600);
    let core = t.ids[0];
    assert!(t.ticks(t.now).is_empty());
    assert_eq!(t.standin(core).map(|st| st.runtime), Some(Runtime::ClaudeCli));
    let job = t.turn(t.now + 2 * 3600 + 60);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    assert!(t.standin(core).is_some());

    // Codex's is over first: it goes back.
    let t = claude_too(LongBlock::StandIn, AgentStandin::Use(Runtime::ClaudeCli), 2 * DAY);
    let core = t.ids[0];
    assert!(t.ticks(t.now).is_empty());
    t.lift(Runtime::CodexCli);
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    assert!(t.standin(core).is_none());
    assert!(job.prompt.starts_with("While Codex was limited you ran on Claude"), "{}", job.prompt);
}

// ---- 6. Counted, stopped, and children ----

#[test]
fn stand_in_turns_count_and_a_child_gets_the_cli_that_runs() {
    let t = graph_with(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)], |g| {
        g.nodes[0].allow_spawn = true;
    });
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    let r = t.send(core, "task");
    let job = t.turn(t.now);
    let child = t.rt.tool_spawn_node(core, &json!({ "name": "qa-2" })).unwrap();
    assert_eq!(child["runtime"], "Claude");
    let line = "자식 qa-2는 Claude로 만들었어요 (Codex 한도 동안)";
    assert!(t.rt.lock().nodes[&core].log.iter().any(|e| e.text == line));
    let named = t.rt.tool_spawn_node(core, &json!({ "name": "qa-3", "runtime": "codex" })).unwrap();
    assert_eq!(named["runtime"], "Codex", "a CLI it names is the one it gets");
    stream(&t.rt, &job, &claude_turn("claude-1", 0.25), t.now);

    let s = t.rt.lock();
    assert_eq!((s.total_turns, s.nodes[&core].turns), (1, 1));
    let claude = &s.nodes[&core].usage_by_runtime[&Runtime::ClaudeCli];
    assert_eq!(claude.turns, 1);
    assert_eq!(claude.usage.cost_usd, 0.25);
    assert_eq!(s.nodes[&core].usage.cost_usd, 0.25);
    assert_eq!(s.requests[&r].usage.cost_usd, 0.25);
    assert!(!s.nodes[&core].usage_by_runtime.contains_key(&Runtime::CodexCli));
}

#[test]
fn stopping_goes_back_to_waiting_and_doesnt_start_again_on_its_own() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    assert_eq!(t.rt.standin_off(core), Ok(()));
    assert_eq!(t.rt.standin_off(core).unwrap_err(), "대신 실행 중이 아니에요");
    assert!(t.standin(core).is_none());
    assert!(t.has_line(core, "↩ 대신하기를 그만뒀어요. Codex 한도가 풀리면 이어서 해요"));
    t.send(core, "more");
    assert!(t.ticks(t.now).is_empty(), "it waits for its own limit");
    assert!(t.standin(core).is_none());
    assert!(t.rt.lock().nodes[&core].held_by_block);
    // The user may start it again.
    assert_eq!(t.rt.standin_on(core), Ok(Some(Runtime::ClaudeCli)));
    assert_eq!(t.turn(t.now).node.runtime, Runtime::ClaudeCli);
}

// ---- A stop is kept with its limit ----

/// dev-core (Codex) stood in on Claude under a weekly Codex limit 3 days long, and the user
/// stopped it; more work waits.
fn stopped() -> T {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    assert_eq!(t.rt.standin_off(core), Ok(()));
    t.send(core, "more");
    t
}

fn reopened(t: &T, saved: Value) -> T {
    let again = AgentRuntime::inert();
    again.resume_project(&serde_json::from_value(saved).unwrap(), true);
    again.share_blocks(t.blocks.clone(), "g");
    again.lock().ready = ReadySource::fixed(Runtime::ALL.map(|r| (r, Readiness::READY)));
    T { blocks: t.blocks.clone(), rt: again, ids: t.ids.clone(), now: t.now }
}

fn saved(t: &T) -> Value {
    let graph = t.rt.lock().graph.clone();
    serde_json::to_value(t.rt.snapshot(&graph)).unwrap()
}

fn declined(t: &T, node: u64) -> Option<super::StandinBlock> {
    t.rt.lock().nodes[&node].standin_declined
}

#[test]
fn a_stop_outlives_a_restart_until_its_own_cli_works_and_a_new_limit_is_stood_in_for_again() {
    let t = stopped();
    let core = t.ids[0];
    let next = reopened(&t, saved(&t));
    let mark = declined(&next, core).expect("the stop is saved");
    assert_eq!((mark.runtime, mark.scope, mark.window), (Runtime::CodexCli, QuotaScope::Account, QuotaWindow::Weekly));
    assert!(next.ticks(next.now).is_empty(), "it waits for its own limit");
    assert!(next.standin(core).is_none());

    // The limit is over: its own CLI goes on, and the mark goes once a turn of it works.
    next.lift(Runtime::CodexCli);
    let job = next.turn(next.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    assert!(declined(&next, core).is_some(), "not before its own CLI got past the limit");
    stream(&next.rt, &job, &success(Runtime::CodexCli), next.now);
    assert!(declined(&next, core).is_none());
    // A new limit is stood in for on its own again.
    next.block(Runtime::CodexCli, 3 * DAY);
    next.send(core, "later");
    assert_eq!(next.turn(next.now).node.runtime, Runtime::ClaudeCli);
}

#[test]
fn the_same_limit_going_on_keeps_a_stop_and_another_limit_clears_it() {
    let t = stopped();
    let core = t.ids[0];
    let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    // Another agent finds the same weekly limit lasts longer: still the one the user stopped for.
    t.blocks.record(key, (t.now + 4 * DAY) * 1000, QuotaWindow::Weekly, "dev-api", "g", t.now * 1000);
    assert!(t.ticks(t.now).is_empty());
    assert!(declined(&t, core).is_some());
    // A 5-hour limit is another one.
    t.blocks.record(key, (t.now + 5 * DAY) * 1000, QuotaWindow::FiveHour, "dev-api", "g", t.now * 1000);
    assert_eq!(t.turn(t.now).node.runtime, Runtime::ClaudeCli);
    assert!(declined(&t, core).is_none());
}

/// A stop for a limit whose reset has passed is over even if no turn of its own CLI ran since:
/// the same weekly limit next week is a new one, stood in for on its own (qa 379).
#[test]
fn a_stop_ends_with_its_limits_reset_without_a_turn_and_next_weeks_limit_is_stood_in_for() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    assert_eq!(t.rt.standin_off(core), Ok(()));
    let mark = declined(&t, core).expect("stopped");
    assert!(mark.known && mark.reset_ms == (t.now + 3 * DAY) * 1000);
    // Nothing to do meanwhile: no turn of Codex ever runs.
    assert!(t.ticks(t.now + DAY).is_empty());
    assert!(declined(&t, core).is_some(), "the limit still holds");
    let later = t.now + 4 * DAY;
    assert!(t.ticks(later).is_empty());
    assert!(declined(&t, core).is_none(), "its reset has passed");
    // Next week, the same weekly limit again: a new one.
    let key = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    t.blocks.record(key, (later + 3 * DAY) * 1000, QuotaWindow::Weekly, "dev-api", "g", later * 1000);
    t.send(core, "next week");
    assert_eq!(t.turn(later).node.runtime, Runtime::ClaudeCli);
}

/// A stop for a wait whose time is only a backoff's next try stays when that time passes: the
/// limit may well go on (qa 376).
#[test]
fn a_stop_for_a_wait_of_unknown_end_stays_past_its_backoff() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    assert_eq!(t.rt.standin_off(core), Ok(()));
    // As if the run had been for a wait of its own whose end was unknown.
    {
        let mut s = t.rt.lock();
        let mark = s.nodes.get_mut(&core).unwrap().standin_declined.as_mut().unwrap();
        (mark.shared, mark.known, mark.window, mark.reset_ms) =
            (false, false, QuotaWindow::Unknown, t.now * 1000 + 60_000);
    }
    t.lift(Runtime::CodexCli);
    assert!(t.ticks(t.now + 3600).is_empty());
    assert!(declined(&t, core).is_some());
}

/// 5.5: a backend's `{ ok, runtime }` for `[Claude로 대신하기]`. A CLI this version doesn't know (or
/// none named) started all the same; only `ok: false` didn't.
#[test]
fn a_backends_stand_in_on_a_cli_this_version_doesnt_know_started() {
    use super::standin_engine::standin_on_answer as answer;
    assert_eq!(answer(&json!({ "ok": true, "runtime": "ClaudeCli" })), Ok(Some(Runtime::ClaudeCli)));
    assert_eq!(answer(&json!({ "ok": true, "runtime": "Agy" })), Ok(Some(Runtime::Agy)));
    assert_eq!(answer(&json!({ "ok": true, "runtime": "FutureCli" })), Ok(None));
    assert_eq!(answer(&json!({ "ok": true })), Ok(None));
    assert_eq!(answer(&json!({ "ok": true, "runtime": null })), Ok(None));
    assert_eq!(answer(&json!({ "ok": false, "runtime": "ClaudeCli" })), Err("대신 실행을 시작하지 못했어요".into()));
    assert_eq!(answer(&json!({ "ok": false, "error": " 로그인해 주세요 " })), Err("로그인해 주세요".into()));
}

/// A stop of a run for a wait of its own: the agent waits for that time again, a limit's reset only
/// if the run's block knew it was one (a backoff's next try stays one).
#[test]
fn a_stopped_runs_own_wait_is_a_known_reset_only_if_its_block_knew_it() {
    for known in [false, true] {
        let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
        let core = t.ids[0];
        t.block(Runtime::CodexCli, 3 * DAY);
        t.send(core, "task");
        let job = t.turn(t.now);
        stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
        let at = (t.now + DAY) * 1000;
        {
            let mut s = t.rt.lock();
            let block = &mut s.nodes.get_mut(&core).unwrap().standin.as_mut().unwrap().block;
            (block.shared, block.known, block.window, block.reset_ms) = (false, known, QuotaWindow::Unknown, at);
        }
        t.lift(Runtime::CodexCli);
        assert_eq!(t.rt.standin_off(core), Ok(()));
        let s = t.rt.lock();
        let n = &s.nodes[&core];
        assert_eq!((n.quota_retry_at_ms, n.quota_known), (Some(at), known));
    }
}

#[test]
fn an_older_save_without_the_stop_or_the_runs_peers_opens() {
    let t = stopped();
    let core = t.ids[0];
    let mut old = saved(&t);
    assert!(old["standin_declined"].get(core.to_string()).is_some(), "{old}");
    old.as_object_mut().unwrap().remove("standin_declined");
    let next = reopened(&t, old);
    assert!(declined(&next, core).is_none());
    // As an older version did: it stands in on its own again.
    assert_eq!(next.turn(next.now).node.runtime, Runtime::ClaudeCli);

    // A run saved before it kept the peers its session knows of.
    let mut old = saved(&next);
    let run = &mut old["standin"][core.to_string()];
    assert!(run.get("handed_over").is_some(), "{run}");
    run.as_object_mut().unwrap().remove("peers_seen");
    let again = reopened(&next, old);
    let st = again.standin(core).unwrap();
    assert_eq!((st.runtime, st.peers_seen), (Runtime::ClaudeCli, None));
}

/// Quota-routing spec 5.1 for the saved state: a CLI a later version added drops only what names
/// it (that agent's stand-in state, that key of `usage_by_runtime`); the rest opens.
#[test]
fn a_saved_state_naming_a_cli_this_version_doesnt_know_opens_without_that_item() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli), ("dev-api", Runtime::ClaudeCli)]);
    let core = t.ids[0];
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    let usage = |t: &T| t.rt.lock().nodes[&core].usage_by_runtime.clone();
    assert_eq!(usage(&t).get(&Runtime::ClaudeCli).map(|u| u.turns), Some(1));
    let old = saved(&t);
    let key = core.to_string();

    // What this version knows reads back as saved, and is saved the same.
    let same = reopened(&t, old.clone());
    assert_eq!((same.standin(core), usage(&same)), (t.standin(core), usage(&t)));
    let again = saved(&same);
    assert_eq!((&again["standin"], &again["usage_by_runtime"]), (&old["standin"], &old["usage_by_runtime"]));

    // A run on a CLI a later version added, or for a limit of one: as if it had none.
    for at in [&["runtime"][..], &["block", "runtime"]] {
        let mut later = old.clone();
        let mut name = &mut later["standin"][&key];
        for field in at {
            name = &mut name[*field];
        }
        *name = json!("FutureCli");
        let project: crate::model::Project = serde_json::from_str(&later.to_string()).expect("it opens");
        assert!(project.standin.is_empty(), "{at:?}");
        assert_eq!(project.graph.nodes.len(), 2);
        let next = reopened(&t, later);
        assert!(next.standin(core).is_none(), "{at:?}");
        assert_eq!(usage(&next), usage(&t), "{at:?}");
    }

    // A CLI a later version added in `usage_by_runtime`: that key left out, the rest kept.
    let mut later = old.clone();
    later["usage_by_runtime"][&key]["FutureCli"] = json!({ "turns": 9 });
    let next = reopened(&t, later);
    assert_eq!((next.standin(core), usage(&next)), (t.standin(core), usage(&t)));

    // A stop for a limit of a CLI a later version added: no stop.
    let stop = stopped();
    let stopped_one = stop.ids[0];
    let mut later = saved(&stop);
    assert!(declined(&reopened(&stop, later.clone()), stopped_one).is_some());
    later["standin_declined"][stopped_one.to_string()]["runtime"] = json!("FutureCli");
    assert!(declined(&reopened(&stop, later), stopped_one).is_none());
}

/// Quota-routing spec 5.1 for the saved state: a kind or scope of limit a later version added (a
/// `monthly` window, a new model family) drops only the entry that has it; the rest opens.
#[test]
fn a_saved_state_naming_a_limit_this_version_doesnt_know_opens_without_that_item() {
    let agents = [("dev-core", Runtime::CodexCli), ("dev-api", Runtime::CodexCli), ("dev-ui", Runtime::CodexCli)];
    let t = graph(LongBlock::StandIn, &agents);
    let (core, api, ui) = (t.ids[0], t.ids[1], t.ids[2]);
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "task");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    let good = t.standin(core).expect("it stands in");
    let mut later = saved(&t);
    let run = later["standin"][core.to_string()].clone();
    for (id, field, value) in [(api, "window", "monthly"), (ui, "scope", "fable")] {
        let mut bad = run.clone();
        bad["block"][field] = json!(value);
        later["standin"][id.to_string()] = bad;
    }
    let project: crate::model::Project = serde_json::from_value(later.clone()).expect("it opens");
    assert_eq!(project.standin.keys().copied().collect::<Vec<_>>(), [core]);
    assert_eq!(project.graph.nodes.len(), 3);
    let next = reopened(&t, later);
    assert_eq!(next.standin(core), Some(good));
    assert!(next.standin(api).is_none() && next.standin(ui).is_none());

    // A stop for a limit of a kind or scope a later version added: no stop.
    let stop = stopped();
    let stopped_one = stop.ids[0];
    for (field, value) in [("window", "monthly"), ("scope", "fable")] {
        let mut later = saved(&stop);
        later["standin_declined"][stopped_one.to_string()][field] = json!(value);
        assert!(declined(&reopened(&stop, later), stopped_one).is_none(), "{field}");
    }
}

// ---- A turn of the run ends as the run's ----

#[test]
fn a_stand_in_turn_stopped_midway_counts_its_session_and_cost_as_the_runs() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.rt.lock().nodes.get_mut(&core).unwrap().session_id = Some("codex-own".into());
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "first");
    let job = t.turn(t.now);
    stream(&t.rt, &job, &claude_turn("claude-1", 0.5), t.now);
    t.send(core, "second");
    let job = t.turn(t.now);
    assert_eq!((job.node.runtime, job.session.as_deref()), (Runtime::ClaudeCli, Some("claude-1")));
    // `대신하기 그만` while the turn runs: it ends on Claude, in Claude's session.
    assert_eq!(t.rt.standin_off(core), Ok(()));
    stream(&t.rt, &job, &claude_turn("claude-1", 0.75), t.now);

    let s = t.rt.lock();
    let n = &s.nodes[&core];
    assert_eq!(n.session_id.as_deref(), Some("codex-own"), "its own session stays");
    assert!(n.claude_cost.is_none(), "a Codex agent has no Claude baseline of its own");
    assert!(n.ended_standin.is_none(), "gone with its turn");
    assert!(n.log.iter().any(|e| e.text.contains("비용 $0.2500")), "the turn cost what it added");
    assert_eq!(n.usage_by_runtime[&Runtime::ClaudeCli].usage.cost_usd, 0.75);
    assert_eq!(n.usage.cost_usd, 0.75);
    drop(s);
    // Its own CLI is next, in its own session.
    t.lift(Runtime::CodexCli);
    t.send(core, "third");
    let job = t.turn(t.now);
    assert_eq!((job.node.runtime, job.session.as_deref()), (Runtime::CodexCli, Some("codex-own")));
}

#[test]
fn a_claude_agents_own_session_and_cost_stay_when_its_codex_turn_is_stopped_midway() {
    let t = graph(LongBlock::StandIn, &[("writer", Runtime::ClaudeCli)]);
    let writer = t.ids[0];
    {
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&writer).unwrap();
        n.session_id = Some("claude-own".into());
        n.claude_cost = Some(super::ClaudeCostBaseline { session_id: "claude-own".into(), total_cost_usd: Some(1.5) });
    }
    t.block(Runtime::ClaudeCli, 3 * DAY);
    t.send(writer, "write");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    let codex = |thread: &str| {
        let mut events = vec![json!({"type":"thread.started","thread_id":thread})];
        events.extend(success(Runtime::CodexCli));
        events
    };
    stream(&t.rt, &job, &codex("codex-1"), t.now);
    t.send(writer, "more");
    let job = t.turn(t.now);
    assert_eq!(job.session.as_deref(), Some("codex-1"));
    assert_eq!(t.rt.standin_off(writer), Ok(()));
    stream(&t.rt, &job, &codex("codex-2"), t.now);

    let s = t.rt.lock();
    let n = &s.nodes[&writer];
    assert_eq!(n.session_id.as_deref(), Some("claude-own"));
    let cost = n.claude_cost.as_ref().map(|c| (c.session_id.as_str(), c.total_cost_usd));
    assert_eq!(cost, Some(("claude-own", Some(1.5))));
    assert_eq!(n.usage_by_runtime[&Runtime::CodexCli].turns, 2);
    assert!(!n.usage_by_runtime.contains_key(&Runtime::ClaudeCli));
}

// ---- What the run's session knows of its peers ----

/// Adds a Claude agent `name` that `to` may send to.
fn add_peer(t: &T, to: u64, name: &str) {
    let mut g = t.rt.lock().graph.clone();
    let id = g.add_agent(Runtime::ClaudeCli, 0., 0.);
    g.node_mut(id).unwrap().name = name.into();
    g.add_edge(to, id).unwrap();
    t.rt.sync_graph(&g);
}

#[test]
fn the_run_is_told_peer_changes_after_its_start_and_the_own_session_all_of_them_when_back() {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    {
        // Its own session has had a turn, and was told its peers (none).
        let mut s = t.rt.lock();
        let peers = s.peer_list(core);
        let n = s.nodes.get_mut(&core).unwrap();
        n.session_id = Some("codex-own".into());
        n.first_turn_done = true;
        n.peers_seen = Some(peers);
    }
    add_peer(&t, core, "dan");
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "first");
    // A new session: its system prompt has the list.
    let job = t.turn(t.now);
    assert_eq!((job.node.runtime, job.first_turn), (Runtime::ClaudeCli, true));
    assert!(!job.prompt.contains("[peers changed]"), "{}", job.prompt);
    stream(&t.rt, &job, &claude_turn("claude-1", 0.1), t.now);
    t.send(core, "second");
    let job = t.turn(t.now);
    assert!(!job.prompt.contains("[peers changed]"), "not told again: {}", job.prompt);
    stream(&t.rt, &job, &claude_turn("claude-1", 0.2), t.now);

    // A change after it started is the run's to be told; a failed turn tells it again.
    add_peer(&t, core, "eve");
    t.send(core, "third");
    let job = t.turn(t.now);
    let told =
        |prompt: &str, name: &str| prompt.contains("[peers changed]") && prompt.contains(&format!("+ new: {name} "));
    assert!(told(&job.prompt, "eve") && !told(&job.prompt, "dan"), "{}", job.prompt);
    {
        // Saved while it runs: neither session has been told for sure.
        let again = restarted(&t.rt);
        let s = again.lock();
        let names = |list: &Option<super::PeerList>| list.as_ref().map(|l| l.len());
        assert_eq!(names(&s.nodes[&core].standin.as_ref().unwrap().peers_seen), Some(1), "dan only");
        assert_eq!(names(&s.nodes[&core].peers_seen), Some(0), "its own session was told none");
    }
    stream(&t.rt, &job, &[failure(Runtime::ClaudeCli, "boom")], t.now);
    t.send(core, "fourth");
    let job = t.turn(t.now);
    assert!(told(&job.prompt, "eve"), "{}", job.prompt);
    stream(&t.rt, &job, &claude_turn("claude-1", 0.3), t.now);

    // Back on its own CLI: its session knows of neither.
    t.lift(Runtime::CodexCli);
    t.send(core, "fifth");
    let job = t.turn(t.now);
    assert_eq!((job.node.runtime, job.session.as_deref()), (Runtime::CodexCli, Some("codex-own")));
    assert!(told(&job.prompt, "dan") && told(&job.prompt, "eve"), "{}", job.prompt);
    stream(&t.rt, &job, &success(Runtime::CodexCli), t.now);
    t.send(core, "sixth");
    assert!(!t.turn(t.now).prompt.contains("[peers changed]"));
}

const CODEX_LIMIT: &str = "You've hit your usage limit. Try again later.";

/// dev-core (Codex) hit a limit whose end Codex doesn't tell, 40 minutes ago: it stands in on
/// Claude, which works a turn.
fn own_wait() -> T {
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    t.send(core, "task");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    stream(&t.rt, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], t.now);
    t.rt.lock().nodes.get_mut(&core).unwrap().quota_since_ms = Some((t.now - 40 * 60) * 1000);
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    assert!(!t.standin(core).unwrap().block.shared);
    stream(&t.rt, &job, &success(Runtime::ClaudeCli), t.now);
    t
}

/// The turns of `node` from now on, `step` seconds apart, each failing with Codex's limit, until
/// `until`. Returns how many ran; none of them may be a stand-in's.
fn codex_keeps_failing(t: &T, node: u64, step: i64, until: i64) -> usize {
    let mut ran = 0;
    let mut at = t.now;
    while at <= until {
        for job in t.ticks(at) {
            assert_eq!(job.node.runtime, Runtime::CodexCli, "no run starts on its own at {}", at - t.now);
            stream(&t.rt, &job, &[failure(Runtime::CodexCli, CODEX_LIMIT)], at);
            ran += 1;
        }
        assert!(t.standin(node).is_none());
        at += step;
    }
    ran
}

#[test]
fn a_stop_holds_while_its_own_wait_comes_and_goes_for_the_same_limit() {
    let t = own_wait();
    let core = t.ids[0];
    assert_eq!(t.rt.standin_off(core), Ok(()));
    // New work lets its own CLI try again at once; it hits the same limit, again and again.
    t.send(core, "more");
    let ran = codex_keeps_failing(&t, core, 31 * 60, t.now + 6 * 3600);
    assert!(ran >= 3, "its own CLI kept trying: {ran}");
    assert!(declined(&t, core).is_some());
    // Its own CLI works again: a later limit may be stood in for on its own.
    let at = t.now + DAY;
    let job = t.turn(at);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    stream(&t.rt, &job, &success(Runtime::CodexCli), at);
    assert!(declined(&t, core).is_none());
}

#[test]
fn a_stop_holds_when_its_own_cli_hits_the_limit_again_after_the_shared_one() {
    let t = stopped();
    let core = t.ids[0];
    t.lift(Runtime::CodexCli);
    let ran = codex_keeps_failing(&t, core, 31 * 60, t.now + 6 * 3600);
    assert!(ran >= 3, "its own CLI kept trying: {ran}");
    assert!(declined(&t, core).is_some(), "the same limit, without a known end now");
}

/// The run is stopped while its turn runs, and Claude's own limit ends that turn: the wait is
/// for Codex's limit, not Claude's (whose block the account keeps).
#[test]
fn a_turn_of_a_stopped_run_that_hits_the_stand_ins_limit_waits_for_its_own() {
    let t = own_wait();
    let core = t.ids[0];
    t.send(core, "second");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::ClaudeCli);
    let own = t.standin(core).unwrap().block.reset_ms;
    assert_eq!(t.rt.standin_off(core), Ok(()));
    assert_eq!(t.rt.lock().nodes[&core].status, super::Status::Running, "its turn still runs");
    let claude_reset = chrono::DateTime::from_timestamp(t.now + DAY, 0).unwrap().to_rfc3339();
    stream(&t.rt, &job, &[failure(Runtime::ClaudeCli, &format!("usage limit · resets {claude_reset}"))], t.now);

    let s = t.rt.lock();
    let n = &s.nodes[&core];
    assert_eq!(n.quota_retry_at_ms, Some(own), "Codex's wait, not Claude's");
    assert_eq!(n.retry.as_ref().map(|r| r.at_ms), Some(own));
    assert!(!n.on_block && !n.held_by_block);
    assert_eq!(n.inbox.len(), 1, "its work waits for it");
    drop(s);
    assert!(t.blocks.covering(Runtime::ClaudeCli, None).is_some(), "Claude's limit is still known");
}

// ---- What the run's session was told about drawings (drawing spec 6) ----

/// The run's session and the agent's own are each told of the guide and of their own drawings, also
/// when the run's turn fails or a restart cuts it off.
#[test]
fn the_run_and_the_own_session_are_told_of_drawings_apart() {
    const FAILED: &str = "[drawing failed]";
    let version = crate::drawing::guide::VERSION;
    let t = graph(LongBlock::StandIn, &[("dev-core", Runtime::CodexCli)]);
    let core = t.ids[0];
    {
        // Its own session is from before there was a guide.
        let mut s = t.rt.lock();
        let n = s.nodes.get_mut(&core).unwrap();
        n.session_id = Some("codex-own".into());
        n.first_turn_done = true;
    }
    let claude = |text: &str| {
        let mut events = claude_turn("claude-1", 0.1);
        events.insert(1, json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}}));
        events
    };
    let of_run = |t: &T| {
        let st = t.standin(core).unwrap();
        (st.drawing.version, st.drawing.problems)
    };
    t.block(Runtime::CodexCli, 3 * DAY);
    t.send(core, "first");
    let job = t.turn(t.now);
    assert!(
        job.drawing_guide.is_none() && job.system.contains(crate::drawing::guide::HINT),
        "its system prompt has it"
    );
    assert_eq!(of_run(&t), (version, 0));
    stream(&t.rt, &job, &claude("```chart\n{\n```"), t.now);

    t.send(core, "second");
    let job = t.turn(t.now);
    assert!(job.prompt.contains(FAILED), "{}", job.prompt);
    assert_eq!(of_run(&t), (version, 1));
    // Saved in the middle of it: not told yet.
    let run = |t: &T| saved(t)["standin"][core.to_string()]["drawing"].clone();
    assert_eq!(run(&t), json!({ "version": version, "problems": 0 }));
    assert!(saved(&t).get("drawing_told").is_none(), "nothing of its own session's");
    stream(&t.rt, &job, &[failure(Runtime::ClaudeCli, "it broke")], t.now);
    assert_eq!(of_run(&t), (version, 0));

    t.send(core, "third");
    let job = t.turn(t.now);
    assert!(job.prompt.contains(FAILED), "the failed turn may never have read it");
    // The last turn of the run ends with a drawing that fails: its own session wrote none.
    t.lift(Runtime::CodexCli);
    assert_eq!(t.rt.standin_off(core), Ok(()));
    stream(&t.rt, &job, &claude("```chart\n{\n```"), t.now);
    t.send(core, "fourth");
    let job = t.turn(t.now);
    assert_eq!(job.node.runtime, Runtime::CodexCli);
    assert!(!job.prompt.contains(FAILED) && job.drawing_guide.is_some(), "{}", job.prompt);
    assert_eq!(t.rt.lock().nodes[&core].drawing.version, version);
    assert!(saved(&t).get("drawing_told").is_none(), "being told");
}
