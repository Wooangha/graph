//! Graphs that only wait for usage limits, and what the backend tells clients about limits
//! (quota-routing spec 2.4 API, 2.5, 7, §11 stage 1 tests 9, 12, 13).

use std::sync::Arc;

use super::health::FailureKind;
use super::{AgentRuntime, BlockKey, LogKind, NodeState, Party, RetryState, RuntimeBlocks, Status};
use crate::model::{Graph, Project, Runtime};
use crate::quota::{QuotaScope, QuotaWindow};

const RESTART_LOG: &str = "멈췄던 작업이 남아 있어요";
const DAY_MS: i64 = 86_400_000;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// What a quota wait looks like (failed, or held by a block without a turn).
fn wait_for_limit(n: &mut NodeState, at_ms: i64, known: bool, held: bool) {
    n.quota_retry_at_ms = Some(at_ms);
    n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms });
    n.failure_kind = Some(FailureKind::Quota);
    n.status = Status::Error;
    n.quota_known = known;
    n.quota_since_ms = Some(now_ms());
    n.held_by_block = held;
    n.resumed = !held;
}

/// lead (Claude) waits for its request to dev (Codex), which failed on a limit that resets at
/// `at_ms`; ui (Codex) is held with a request of the user's until then too.
struct Waiting {
    rt: AgentRuntime,
    lead: u64,
    dev: u64,
    ui: u64,
    writer: u64,
}

fn waiting(at_ms: i64, known: bool) -> Waiting {
    let mut g = Graph::default();
    let mut add = |name: &str, runtime| {
        let id = g.add_agent(runtime, 0., 0.);
        g.node_mut(id).unwrap().name = name.into();
        id
    };
    let (lead, dev, ui, writer) = (
        add("lead", Runtime::ClaudeCli),
        add("dev", Runtime::CodexCli),
        add("ui", Runtime::CodexCli),
        add("writer", Runtime::ClaudeCli),
    );
    let rt = AgentRuntime::inert();
    rt.sync_graph(&g);
    let mut s = rt.lock();
    let plan = s.new_request(Party::User, lead, "plan".into(), None);
    s.nodes.get_mut(&lead).unwrap().inbox.clear();
    s.requests.get_mut(&plan).unwrap().started_ms = Some(now_ms());
    let build = s.new_request(Party::Node(lead), dev, "build".into(), Some(plan));
    s.requests.get_mut(&build).unwrap().started_ms = Some(now_ms());
    wait_for_limit(s.nodes.get_mut(&dev).unwrap(), at_ms, known, false);
    s.new_request(Party::User, ui, "layout".into(), None);
    wait_for_limit(s.nodes.get_mut(&ui).unwrap(), at_ms, known, true);
    for id in [lead, dev, ui, writer] {
        s.refresh_status(id);
    }
    drop(s);
    Waiting { rt, lead, dev, ui, writer }
}

/// The saved graph opened again, with `auto_resume`, by a backend that still has the Codex
/// block that holds ui (its reset is dev's wake-up time, before the buffer).
fn reopened(rt: &AgentRuntime, auto_resume: bool) -> AgentRuntime {
    let graph = rt.lock().graph.clone();
    let saved: Project = serde_json::from_slice(&serde_json::to_vec(&rt.snapshot(&graph)).unwrap()).unwrap();
    let blocks = Arc::<RuntimeBlocks>::default();
    let codex = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    let at = saved.queues.values().find_map(|q| q.quota_retry_at_ms).unwrap();
    blocks.record(codex, at - super::WAKE_BUFFER_MS, QuotaWindow::Weekly, "dev", "g", now_ms());
    let again = AgentRuntime::inert();
    again.share_blocks(blocks, "g");
    again.resume_project(&saved, auto_resume);
    again
}

fn restart_logs(rt: &AgentRuntime) -> usize {
    let s = rt.lock();
    s.nodes.values().flat_map(|n| &n.log).filter(|e| e.kind == LogKind::System && e.text.contains(RESTART_LOG)).count()
}

// ---- 12. A graph that only waits for known limits ----

#[test]
fn a_graph_that_only_waits_for_known_limits_goes_on_after_any_restart_without_a_restart_log() {
    let at = now_ms() + 2 * DAY_MS;
    let w = waiting(at, true);
    assert!(super::waits_only_outside(&w.rt.lock(), now_ms()));
    for auto_resume in [false, true] {
        let again = reopened(&w.rt, auto_resume);
        assert!(!again.is_paused(), "auto_resume {auto_resume}: nothing to decide");
        assert_eq!(restart_logs(&again), 0);
        {
            let s = again.lock();
            assert!(super::waits_only_outside(&s, now_ms()));
            assert_eq!(s.nodes[&w.lead].status, Status::Waiting);
            for id in [w.dev, w.ui] {
                assert_eq!((s.nodes[&id].quota_retry_at_ms, s.nodes[&id].quota_known), (Some(at), true));
            }
        }
        // Nothing starts before the time; at the time one of them tests the limit by itself.
        assert!(again.collect_tick_at(now_ms() / 1000 + 60).is_empty());
        let started: Vec<u64> = again.collect_tick_at(at / 1000 + 1).iter().map(|j| j.node.id).collect();
        assert!(started.contains(&w.dev) || started.contains(&w.ui), "{started:?}");
    }
}

#[test]
fn an_unknown_reset_or_other_work_follows_auto_resume_as_before() {
    let at = now_ms() + 2 * DAY_MS;
    // A limit whose reset is unknown.
    let unknown = waiting(at, false);
    // A known one, and another agent with something to do.
    let other = waiting(at, true);
    other.rt.lock().new_request(Party::User, other.writer, "notes".into(), None);
    for w in [&unknown, &other] {
        assert!(!super::waits_only_outside(&w.rt.lock(), now_ms()));
        let paused = reopened(&w.rt, false);
        assert!(paused.is_paused());
        assert!(restart_logs(&paused) > 0);
        assert!(!reopened(&w.rt, true).is_paused());
    }
}

#[test]
fn a_reset_that_passed_while_the_backend_was_off_pauses_without_auto_resume() {
    let w = waiting(now_ms() + 2 * DAY_MS, true);
    let passed = now_ms() - 60_000;
    for id in [w.dev, w.ui] {
        let mut s = w.rt.lock();
        let n = s.nodes.get_mut(&id).unwrap();
        n.quota_retry_at_ms = Some(passed);
        n.retry = Some(RetryState { kind: FailureKind::Quota, attempt: 1, at_ms: passed });
    }
    let paused = reopened(&w.rt, false);
    assert!(paused.is_paused());
    assert!(restart_logs(&paused) > 0);
    assert!(!reopened(&w.rt, true).is_paused());
}

#[test]
fn a_network_retry_a_running_turn_or_a_ready_item_is_more_than_waiting_outside() {
    let at = now_ms() + 2 * DAY_MS;
    let check = |change: &dyn Fn(&mut super::State, &Waiting)| {
        let w = waiting(at, true);
        change(&mut w.rt.lock(), &w);
        super::waits_only_outside(&w.rt.lock(), now_ms())
    };
    assert!(check(&|_, _| {}));
    assert!(!check(&|s, w| {
        let n = s.nodes.get_mut(&w.ui).unwrap();
        n.retry = Some(RetryState { kind: FailureKind::Network, attempt: 1, at_ms: at });
    }));
    assert!(!check(&|s, w| s.nodes.get_mut(&w.writer).unwrap().status = Status::Running));
    assert!(!check(&|s, w| {
        s.new_request(Party::User, w.writer, "notes".into(), None);
    }));
    // Another child answered lead, which can go on with that now.
    assert!(!check(&|s, w| {
        let plan = s.requests.values().find(|r| r.to == w.lead).unwrap().id;
        let other = s.new_request(Party::Node(w.lead), w.writer, "notes".into(), Some(plan));
        s.nodes.get_mut(&w.writer).unwrap().inbox.clear();
        s.deliver_reply(other, "done".into(), false);
    }));
    // An open request nobody below waits on for a limit.
    assert!(!check(&|s, w| {
        s.new_request(Party::User, w.lead, "more".into(), None);
        s.nodes.get_mut(&w.lead).unwrap().inbox.clear();
    }));
    // Nothing waits for a limit: idle, not "waiting outside".
    assert!(!super::waits_only_outside(&AgentRuntime::inert().lock(), now_ms()));
}

// ---- The block's "waiting" mark ----

#[test]
fn waiting_out_a_block_is_saved_with_it_and_goes_with_it() {
    let dir = std::env::temp_dir().join(format!("aig-wait-{}", super::new_token()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(super::BLOCKS_FILE);
    let codex = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
    let reset = now_ms() + DAY_MS;
    let blocks = RuntimeBlocks::open(file.clone(), now_ms());
    blocks.record(codex, reset, QuotaWindow::Weekly, "dev", "g", now_ms());
    assert!(!blocks.list()[0].waiting);
    assert!(blocks.mark_waiting(codex));
    assert!(!blocks.mark_waiting(BlockKey { runtime: Runtime::ClaudeCli, scope: QuotaScope::Account }));
    let again = RuntimeBlocks::open(file.clone(), now_ms());
    assert!(again.list()[0].waiting, "kept over a restart");
    // The same limit found again stays waited out; once it is over, a new one is not.
    again.record(codex, reset + 60_000, QuotaWindow::Weekly, "dev", "g", now_ms());
    assert!(again.list()[0].waiting);
    assert!(again.clear_covering(Runtime::CodexCli, None));
    again.record(codex, reset, QuotaWindow::Weekly, "dev", "g", now_ms());
    assert!(!again.list()[0].waiting);
    assert!(!RuntimeBlocks::open(file, now_ms()).list()[0].waiting);
    std::fs::remove_dir_all(dir).ok();
}

// ---- Through the API of a backend ----

#[cfg(unix)]
mod api {
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};

    use super::*;
    use crate::daemon::Hub;
    use crate::remote::{RemoteClient, RemoteServer};
    use crate::store::{Store, StoreIndex};

    /// A backend on a temporary store with one graph of Codex agents. Each agent runs a stand-in
    /// CLI: a `slow` one never answers, the others answer at once.
    struct Backend {
        dir: std::path::PathBuf,
        hub: Arc<Hub>,
        server: RemoteServer,
        graph: String,
        rt: AgentRuntime,
        nodes: Vec<u64>,
    }

    impl Drop for Backend {
        fn drop(&mut self) {
            self.server.stop();
            self.hub.shutdown();
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    fn fake_cli(path: &std::path::Path, slow: bool) {
        use std::os::unix::fs::PermissionsExt;
        let answer = if slow {
            "sleep 30\n"
        } else {
            "echo '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}'\necho '{\"type\":\"turn.completed\"}'\n"
        };
        std::fs::write(path, format!("#!/bin/sh\ncat > /dev/null\n{answer}")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn backend(agents: &[bool]) -> Backend {
        let dir = std::env::temp_dir().join(format!("aig-outside-{}", super::super::new_token()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::in_dir(dir.clone());
        let mut graph = Graph::default();
        let nodes = agents
            .iter()
            .enumerate()
            .map(|(i, slow)| {
                let name = format!("agent-{i}-{}", super::super::new_token());
                let cli = dir.join(format!("cli-{i}"));
                fake_cli(&cli, *slow);
                super::super::scheduler::TEST_LAUNCHERS.lock().unwrap().push((name.clone(), cli));
                let id = graph.add_agent(Runtime::CodexCli, 0., 0.);
                let n = graph.node_mut(id).unwrap();
                n.name = name;
                n.workdir = dir.display().to_string();
                id
            })
            .collect();
        let project = Project { graph, ..Default::default() };
        let meta = store.create_graph(&mut StoreIndex::default(), "", "outside", &project).unwrap();
        let hub = Hub::open(Store::in_dir(dir.clone())).unwrap();
        let rt = hub.graph(&meta.id).unwrap().rt.clone();
        let server = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        Backend { dir, hub, server, graph: meta.id, rt, nodes }
    }

    impl Backend {
        /// With a test's time limit: a real client gives up after 5 s, which a busy test machine
        /// can take to answer without anything being wrong.
        fn client(&self) -> RemoteClient {
            RemoteClient::new(self.server.port(), self.server.token().to_string()).with_timeout(Duration::from_secs(60))
        }

        fn graphs(&self) -> Value {
            self.client().call("GET", "/api/graphs", None).unwrap()
        }

        fn status(&self) -> Value {
            self.graphs()["status"][&self.graph].clone()
        }

        fn send(&self, node: u64, text: &str) -> u64 {
            let path = format!("/api/g/{}/node/{node}/message", self.graph);
            self.client().call("POST", &path, Some(&json!({ "content": text }))).unwrap()["request_id"]
                .as_u64()
                .unwrap()
        }

        fn stop_if_replaceable(&self) -> anyhow::Result<Value> {
            self.client().call("POST", "/api/shutdown", Some(&json!({ "if_replaceable": true })))
        }

        fn wait(&self, what: &str, done: impl Fn(&super::super::State) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !done(&self.rt.lock()) {
                assert!(Instant::now() < deadline, "timed out waiting until {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    fn refused_busy(result: anyhow::Result<Value>) {
        let error = result.unwrap_err();
        let api = error.downcast_ref::<crate::remote::RemoteApiError>().expect("an answer of the backend");
        assert_eq!((api.status, api.message.as_str()), (409, "busy"));
    }

    // ---- 9 and 12: a user's request held by a block ----

    #[test]
    fn a_users_request_held_by_a_block_starts_no_turn_shows_in_graphs_and_lets_the_backend_be_replaced() {
        let b = backend(&[false]);
        let dev = b.nodes[0];
        let reset = now_ms() + DAY_MS;
        let codex = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
        b.hub.blocks().record(codex, reset, QuotaWindow::Weekly, "dev-core", "elsewhere", reset - DAY_MS);
        let request = b.send(dev, "task");
        b.wait("the request is held", |s| s.nodes[&dev].held_by_block);
        std::thread::sleep(Duration::from_millis(300));
        {
            let s = b.rt.lock();
            assert!(s.requests[&request].open && s.requests[&request].started_ms.is_none(), "no turn");
            assert_eq!(s.nodes[&dev].turns, 0);
        }

        let graphs = b.graphs();
        let blocks = graphs["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        // `held`: who it holds back now, in every loaded graph, for the app's limit item.
        let name = b.rt.lock().graph.node(dev).unwrap().name.clone();
        assert_eq!(
            blocks[0],
            json!({ "runtime": "CodexCli", "scope": "account", "reset_ms": reset, "window": "weekly",
                    "first_node": "dev-core", "graph": "elsewhere", "observed_ms": reset - DAY_MS, "waiting": false,
                    "waits_by_setting": false,
                    "held": [{ "graph": b.graph, "graph_name": "outside", "node": dev, "name": name,
                               "long_block": "ask", "standin": null,
                               "standin_refusal": "Claude로 대신할 수 없어요: 실행 환경을 점검하고 있어요" }],
                    "standing": [] })
        );
        let status = &graphs["status"][&b.graph];
        assert_eq!((status["limited"].as_u64(), status["retrying"].as_u64()), (Some(1), Some(1)));
        assert_eq!(status["errors"].as_u64(), Some(0));
        assert_eq!(status["replaceable"], true, "it only waits for a known limit");
        // The node tells a held, known limit from a short retry.
        let state = b.client().call("GET", &format!("/api/g/{}/state", b.graph), None).unwrap();
        let node = state["nodes"].as_array().unwrap().iter().find(|n| n["id"] == dev).unwrap().clone();
        assert_eq!((node["held_by_block"].clone(), node["quota_known"].clone()), (json!(true), json!(true)));
        assert_eq!(node["quota_retry_at_ms"].as_i64(), Some(reset + super::super::WAKE_BUFFER_MS));
        let mirror = b.client().call("POST", &format!("/api/g/{}/mirror", b.graph), Some(&json!({}))).unwrap();
        let node = mirror["nodes"].as_array().unwrap().iter().find(|n| n["id"] == dev).unwrap().clone();
        assert_eq!((node["held_by_block"].clone(), node["quota_known"].clone()), (json!(true), json!(true)));
        let app = AgentRuntime::inert();
        app.apply_test_mirror(&mirror);
        {
            let s = app.lock();
            let n = &s.nodes[&dev];
            assert!(n.held_by_block && n.quota_known && n.quota_since_ms.is_some(), "the app's copy has them too");
        }

        // `[기다리기]`: kept by the backend, for every screen.
        let waited = b.client().call("POST", "/api/blocks/codex/account/wait", Some(&json!({}))).unwrap();
        assert_eq!(waited["blocks"][0]["waiting"], true);
        assert_eq!(b.graphs()["blocks"][0]["waiting"], true);
        b.client().call("POST", "/api/blocks/CodexCli/account/wait", Some(&json!({}))).unwrap();
        assert!(RuntimeBlocks::open(b.dir.join(super::super::BLOCKS_FILE), now_ms()).list()[0].waiting);
        for missing in
            ["/api/blocks/claude/account/wait", "/api/blocks/codex/opus/wait", "/api/blocks/vim/account/wait"]
        {
            let error = b.client().call("POST", missing, Some(&json!({}))).unwrap_err();
            assert_eq!(error.downcast_ref::<crate::remote::RemoteApiError>().unwrap().status, 404);
        }

        // Stopped for a newer backend: then no new turn starts, even once the block is gone.
        b.stop_if_replaceable().unwrap();
        assert!(b.hub.quit_requested());
        b.hub.blocks().clear_covering(Runtime::CodexCli, None);
        std::thread::sleep(Duration::from_millis(500));
        let s = b.rt.lock();
        assert!(s.requests[&request].open && s.requests[&request].started_ms.is_none());
        assert_ne!(s.nodes[&dev].status, Status::Running);
    }

    // ---- 12: what keeps a backend from being replaced ----

    #[test]
    fn a_running_turn_keeps_the_backend_and_turns_go_on_after_the_refusal() {
        let b = backend(&[true, false]);
        let (slow, quick) = (b.nodes[0], b.nodes[1]);
        b.send(slow, "long task");
        b.wait("the turn runs", |s| s.nodes[&slow].status == Status::Running);
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        assert!(!b.hub.quit_requested());
        let request = b.send(quick, "short task");
        b.wait("a new turn ran", |s| !s.requests[&request].open);
    }

    #[test]
    fn an_idle_graph_is_replaceable_but_not_when_paused_or_unsaved() {
        let b = backend(&[false]);
        let status = b.status();
        assert_eq!((status["replaceable"].clone(), status["limited"].as_u64()), (json!(true), Some(0)));
        b.rt.lock().paused = true;
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        b.rt.lock().paused = false;
        b.hub.set_save_error(&b.graph, "disk full");
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        assert!(!b.hub.quit_requested());
    }

    // ---- ask-user spec 8 stage 1, checks 11 and 16 ----

    /// `dev` handles a request of the user and waits for the user to answer its question.
    fn dev_asks_the_user(b: &Backend) -> (u64, u64) {
        let dev = b.nodes[0];
        let mut s = b.rt.lock();
        let request = s.new_request(Party::User, dev, "task".into(), None);
        s.nodes.get_mut(&dev).unwrap().inbox.clear();
        s.requests.get_mut(&request).unwrap().started_ms = Some(now_ms());
        let ask = super::super::Ask { to_user: true, question: "어느 쪽?".into(), ..Default::default() };
        let q = s.new_request_with(Party::Node(dev), 0, "어느 쪽?".into(), Some(request), Some(ask));
        s.nodes.get_mut(&dev).unwrap().status = Status::Waiting;
        (request, q)
    }

    #[test]
    fn a_graph_that_only_waits_for_the_user_lets_the_backend_be_replaced() {
        let b = backend(&[false, false]);
        let (request, q) = dev_asks_the_user(&b);
        assert_eq!(b.status()["questions"], 1);
        assert_eq!(b.status()["replaceable"], true, "days of waiting for the user don't keep an old backend");
        // Not while another agent has work to take, a turn runs, it is paused or unsaved.
        let other = b.nodes[1];
        let work = b.rt.lock().new_request(Party::User, other, "more".into(), None);
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        {
            let mut s = b.rt.lock();
            s.nodes.get_mut(&other).unwrap().inbox.clear();
            let r = s.requests.get_mut(&work).unwrap();
            r.open = false;
            r.status = super::super::RequestStatus::Answered;
        }
        assert_eq!(b.status()["replaceable"], true);
        b.rt.lock().nodes.get_mut(&other).unwrap().status = Status::Running;
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        b.rt.lock().nodes.get_mut(&other).unwrap().status = Status::Idle;
        let retry = RetryState { kind: FailureKind::Network, attempt: 1, at_ms: now_ms() + 60_000 };
        b.rt.lock().nodes.get_mut(&other).unwrap().retry = Some(retry);
        assert_eq!(b.status()["replaceable"], false, "a retry is due");
        b.rt.lock().nodes.get_mut(&other).unwrap().retry = None;
        b.rt.lock().paused = true;
        assert_eq!(b.status()["replaceable"], false);
        b.rt.lock().paused = false;
        b.hub.set_save_error(&b.graph, "disk full");
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        assert!(!b.hub.quit_requested(), "the backend goes on after each 409");
        b.rt.bump();
        b.hub.save_changed();
        assert_eq!(b.status()["replaceable"], true);
        assert!(b.rt.lock().requests[&request].open && b.rt.lock().requests[&q].open);
        b.stop_if_replaceable().unwrap();
        assert!(b.hub.quit_requested());
    }

    #[test]
    fn a_limit_with_an_unknown_reset_keeps_the_backend() {
        let b = backend(&[false]);
        let dev = b.nodes[0];
        {
            let mut s = b.rt.lock();
            s.new_request(Party::User, dev, "task".into(), None);
            wait_for_limit(s.nodes.get_mut(&dev).unwrap(), now_ms() + 30 * 60_000, false, false);
        }
        assert_eq!(b.status()["replaceable"], false);
        refused_busy(b.stop_if_replaceable());
        // The same wait with a known reset: replaceable.
        b.rt.lock().nodes.get_mut(&dev).unwrap().quota_known = true;
        assert_eq!(b.status()["replaceable"], true);
        b.stop_if_replaceable().unwrap();
        assert!(b.hub.quit_requested());
    }

    // ---- 13. /api/quota ----

    #[test]
    fn the_backend_tells_the_limits_of_all_three_clis_and_why_one_is_unknown() {
        let b = backend(&[]);
        let v = b.client().with_timeout(Duration::from_secs(30)).call("GET", "/api/quota", None).unwrap();
        let quotas: crate::quota::Quotas = serde_json::from_value(v.clone()).unwrap();
        // The stand-in backend finds no CLI: Antigravity can't be asked.
        let crate::quota::QuotaInfo::Missing(why) = &quotas.agy else { panic!("agy: {v}") };
        assert!(why.contains("agy"), "{why}");
        for info in [&quotas.claude, &quotas.codex] {
            if let crate::quota::QuotaInfo::Missing(why) = info {
                assert!(!why.trim().is_empty());
            }
        }
        assert!(v["agy"]["Missing"].is_string());
        assert!(quotas.checked_at > 0);
    }

    // ---- quota-routing spec 11장 2단계 자 1: the stand-in APIs and the data of 기다리기 ----

    #[test]
    fn the_block_button_stands_in_for_whom_it_may_and_an_agent_can_start_and_stop() {
        use crate::model::{AgentStandin, LongBlock};
        let b = backend(&[false, false]);
        let (dev, stays) = (b.nodes[0], b.nodes[1]);
        b.rt.lock().ready = super::super::ReadySource::fixed([(
            Runtime::ClaudeCli,
            super::super::standin::Readiness { ready: super::super::standin::Ready::Yes, guards: None },
        )]);
        let user = |change: &dyn Fn(&mut Graph)| {
            b.rt.lock()
                .change_graph(super::super::ChangeSource::user_save(), |g| {
                    change(g);
                    Ok::<_, std::convert::Infallible>(())
                })
                .unwrap();
        };
        user(&|g| g.node_mut(stays).unwrap().standin = AgentStandin::Never);
        let reset = now_ms() + DAY_MS;
        let codex = BlockKey { runtime: Runtime::CodexCli, scope: QuotaScope::Account };
        b.hub.blocks().record(codex, reset, QuotaWindow::Weekly, "dev-core", "elsewhere", reset - DAY_MS);
        b.send(dev, "task");
        b.send(stays, "task");
        b.wait("both are held", |s| s.nodes[&dev].held_by_block && s.nodes[&stays].held_by_block);
        // No turn starts after the button: what runs on Claude is not this test's business.
        b.rt.lock().paused = true;

        // Before: who the button would run, and why the other waits. The graph asks.
        let block = b.graphs()["blocks"][0].clone();
        assert_eq!(block["waits_by_setting"], false);
        let held = block["held"].as_array().unwrap().clone();
        let of = |id: u64| held.iter().find(|h| h["node"] == id).unwrap().clone();
        assert_eq!((of(dev)["long_block"].clone(), of(dev)["standin"].clone()), (json!("ask"), json!("ClaudeCli")));
        assert_eq!(of(dev)["standin_refusal"], Value::Null);
        assert_eq!(of(stays)["standin"], Value::Null);
        assert_eq!(
            of(stays)["standin_refusal"],
            "Claude로 대신할 수 없어요: 이 에이전트는 대신하지 않도록 설정돼 있어요"
        );

        // The inbox item's button: one starts, one is left, and said so.
        let c = b.client();
        let unknown = c.call("POST", "/api/blocks/claude/account/standin", Some(&json!({}))).unwrap_err();
        assert_eq!(unknown.downcast_ref::<crate::remote::RemoteApiError>().unwrap().status, 404);
        let v = c.call("POST", "/api/blocks/codex/account/standin", Some(&json!({}))).unwrap();
        assert_eq!((v["started"].as_u64(), v["rest"].as_u64()), (Some(1), Some(1)));
        assert_eq!(v["note"], "1개는 대신할 수 없어서 기다려요");
        // Only the one left waits; its graph still asks.
        let held = v["blocks"][0]["held"].as_array().unwrap().clone();
        assert_eq!(held.iter().map(|h| h["node"].as_u64().unwrap()).collect::<Vec<_>>(), [stays]);
        // Who runs on another CLI because of it, from every loaded graph (5.5, 7a).
        let standing = v["blocks"][0]["standing"].as_array().unwrap().clone();
        assert_eq!(standing.len(), 1, "{standing:?}");
        let name = b.rt.lock().graph.node(dev).unwrap().name.clone();
        let since = b.rt.lock().nodes[&dev].standin.as_ref().unwrap().since_ms;
        assert_eq!(
            standing[0],
            json!({ "graph": b.graph, "graph_name": "outside", "node": dev, "name": name,
                    "runtime": "ClaudeCli", "since_ms": since })
        );
        // `/api/inbox` has the same blocks.
        let inbox = c.call("GET", "/api/inbox", None).unwrap();
        assert_eq!(inbox["blocks"], b.graphs()["blocks"]);
        assert_eq!(inbox["blocks"][0]["standing"][0]["node"], dev);

        // The agent's state says so, on the backend and in the app's copy.
        let mirror = c.call("POST", &format!("/api/g/{}/mirror", b.graph), Some(&json!({}))).unwrap();
        let node = mirror["nodes"].as_array().unwrap().iter().find(|n| n["id"] == dev).unwrap().clone();
        assert_eq!(node["standin"]["runtime"], "ClaudeCli");
        let state = c.call("GET", &format!("/api/g/{}/state", b.graph), None).unwrap();
        let node = state["nodes"].as_array().unwrap().iter().find(|n| n["id"] == dev).unwrap().clone();
        assert_eq!(node["standin"]["runtime"], "ClaudeCli");
        assert!(node["usage_by_runtime"].is_object());
        let app = AgentRuntime::inert();
        app.apply_test_mirror(&mirror);
        assert_eq!(app.lock().nodes[&dev].standin.as_ref().map(|s| s.runtime), Some(Runtime::ClaudeCli));

        // One agent: stop, start again, and a refusal word for word.
        let node_path = |id: u64| format!("/api/g/{}/node/{id}/standin", b.graph);
        assert_eq!(c.call("POST", &node_path(dev), Some(&json!({ "on": false }))).unwrap()["ok"], true);
        assert!(b.rt.lock().nodes[&dev].standin.is_none());
        let again = c.call("POST", &node_path(dev), Some(&json!({ "on": true }))).unwrap();
        assert_eq!(again["runtime"], "ClaudeCli");
        let refused = c.call("POST", &node_path(stays), Some(&json!({ "on": true }))).unwrap_err();
        let api = refused.downcast_ref::<crate::remote::RemoteApiError>().unwrap();
        assert_eq!(
            (api.status, api.message.as_str()),
            (409, "Claude로 대신할 수 없어요: 이 에이전트는 대신하지 않도록 설정돼 있어요")
        );
        let bad = c.call("POST", &node_path(dev), Some(&json!({}))).unwrap_err();
        assert_eq!(bad.downcast_ref::<crate::remote::RemoteApiError>().unwrap().status, 400);

        // 기다리기: every agent the block holds is in a graph that waits: no button, no badge.
        user(&|g| g.limits.long_block = LongBlock::Wait);
        let block = b.graphs()["blocks"][0].clone();
        assert_eq!(block["waits_by_setting"], true);
        assert_eq!(block["held"][0]["long_block"], "wait");
    }
}
