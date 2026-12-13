//! A runtime that mirrors a graph running in a backend (local daemon or a remote PC through an
//! SSH tunnel). Its [`State`] is filled from the backend's long-poll `mirror` endpoint, so the
//! desktop UI reads it exactly like a local runtime; actions are forwarded over HTTP. Closing a
//! mirror never stops the backend's agents.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::model::Graph;
use crate::remote::{RemoteApiError, RemoteClient};

use super::types::{LogEntry, NodeState, Request, Status};
use super::{AgentRuntime, State};

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const MAX_MIRROR_LOG: usize = 4000;

/// How long one mirror long-poll waits for news. Short enough that a tunnel that stopped
/// answering (without closing) is noticed within seconds, not half a minute.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const MIRROR_WAIT_S: u64 = 8;

/// The request never got a real answer from the backend: refused, reset, timed out, or cut off
/// mid-response (a server going away can do any of these). Only a backend that answered with
/// an error status refused the request; everything else is sent again (edits and actions are
/// safe to repeat).
fn is_transport_error(error: &anyhow::Error) -> bool {
    error.chain().all(|c| c.downcast_ref::<RemoteApiError>().is_none())
}

pub(super) fn action_error(error: &anyhow::Error) -> String {
    if let Some(api) = error.downcast_ref::<RemoteApiError>() {
        return api.message.clone();
    }
    if let Some(io) = error.chain().find_map(|cause| cause.downcast_ref::<std::io::Error>()) {
        return format!("백엔드에 연결할 수 없어요: {io}");
    }
    format!("백엔드 응답을 읽을 수 없어요: {}", error.root_cause())
}

/// Where a mirror forwards its actions.
pub struct Binding {
    pub client: RemoteClient,
    pub graph_id: String,
    stop: AtomicBool,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    connected: AtomicBool,
    /// Increments when a snapshot establishes a new backend baseline, under the state lock.
    snapshot_generation: AtomicU64,
    /// Backend version of the last applied snapshot, also written under the state lock.
    snapshot_version: AtomicU64,
    last_error: Mutex<Option<String>>,
    /// Actions and graph pushes waiting for the sender thread, so the UI never waits on the network.
    outbox: Mutex<Outbox>,
    outbox_ready: Condvar,
    /// A job taken from the outbox is being sent.
    sending: AtomicBool,
    /// Graph pushes the backend refused (not lost on the way): the editor drops its undo history.
    graph_rejections: AtomicU64,
}

/// Queued work for the backend, sent in order. Graph pushes coalesce: only the newest is sent.
#[derive(Default)]
struct Outbox {
    jobs: VecDeque<Job>,
    graph: Option<(Graph, u64)>,
    /// The binding that took over after a reconnect: a send that fails here afterwards goes there.
    successor: Option<std::sync::Weak<Binding>>,
}

enum Job {
    Post(String, Value),
    PushGraph,
}

impl Binding {
    fn path(&self, rest: &str) -> String {
        format!("/api/g/{}{rest}", self.graph_id)
    }

    /// Queues an action for the sender thread; failures are remembered for the UI.
    pub(super) fn post(&self, rest: &str, body: Value) {
        self.enqueue(Job::Post(rest.to_string(), body), None);
    }

    fn enqueue(&self, job: Job, graph: Option<(Graph, u64)>) {
        let mut out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        let push = matches!(job, Job::PushGraph);
        if let Some(g) = graph {
            out.graph = Some(g);
        }
        // One queued push is enough: it sends whatever graph is newest when its turn comes.
        if !(push && out.jobs.iter().any(|j| matches!(j, Job::PushGraph))) {
            out.jobs.push_back(job);
        }
        self.outbox_ready.notify_one();
    }

    /// Next queued job, or `None` once the mirror is closed and everything queued was sent
    /// (switching graphs right after an edit or a stop still delivers it).
    ///
    /// While the backend is unreachable nothing is handed out (checked here, under the lock, so
    /// a job queued just as the connection drops can't slip out to a dead backend); it is sent
    /// when the connection returns, or stays for the next connection's mirror to take over.
    fn next_job(&self) -> Option<(Job, Option<(Graph, u64)>)> {
        let mut out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let connected = self.connected.load(Ordering::Relaxed);
            if connected && let Some(job) = out.jobs.pop_front() {
                let graph = matches!(job, Job::PushGraph).then(|| out.graph.take()).flatten();
                self.sending.store(true, Ordering::Relaxed);
                return Some((job, graph));
            }
            if self.stop.load(Ordering::Relaxed) && (!connected || out.jobs.is_empty()) {
                return None;
            }
            out = self.outbox_ready.wait_timeout(out, Duration::from_millis(300)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Puts a job that could not be delivered back at the head of the queue. A graph is restored
    /// only if no newer one was queued meanwhile.
    fn requeue_front(&self, job: Job, graph: Option<(Graph, u64)>) {
        let mut out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        // Handed over while this one was on its way: it belongs to the new connection now.
        if let Some(next) = out.successor.as_ref().and_then(std::sync::Weak::upgrade) {
            drop(out);
            next.requeue_front(job, graph);
            next.outbox_ready.notify_one();
            return;
        }
        if let Some(g) = graph
            && out.graph.is_none()
        {
            out.graph = Some(g);
        }
        if !(matches!(job, Job::PushGraph) && out.jobs.iter().any(|j| matches!(j, Job::PushGraph))) {
            out.jobs.push_front(job);
        }
    }

    /// Whether a newer graph is already waiting to be sent.
    fn graph_waiting(&self) -> bool {
        self.outbox.lock().unwrap_or_else(|e| e.into_inner()).graph.is_some()
    }

    /// Actions or edits not yet sent.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn unsent(&self) -> bool {
        let out = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        !out.jobs.is_empty() || out.graph.is_some()
    }

    /// Moves everything not yet sent to `to` (the same graph on a new connection), including
    /// a send still in flight here if it fails later.
    fn hand_over(&self, to: &Arc<Binding>) {
        let (taken_jobs, taken_graph) = {
            let mut mine = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
            mine.successor = Some(Arc::downgrade(to));
            (std::mem::take(&mut mine.jobs), mine.graph.take())
        };
        let mut out = to.outbox.lock().unwrap_or_else(|e| e.into_inner());
        if taken_graph.is_some() {
            out.graph = taken_graph;
        }
        let mut jobs = taken_jobs;
        jobs.extend(std::mem::take(&mut out.jobs));
        out.jobs = jobs;
        to.outbox_ready.notify_one();
    }

    pub(super) fn post_result(&self, rest: &str, body: Value) -> anyhow::Result<Value> {
        match self.client.call("POST", &self.path(rest), Some(&body)) {
            Ok(v) => {
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Ok(v)
            }
            Err(e) => {
                let message = action_error(&e);
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
                // The message for the user on top; the cause stays below for `is_transport_error`.
                Err(e.context(message))
            }
        }
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// How many graph pushes the backend refused so far. Transport failures don't count: those
    /// are sent again.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn graph_rejections(&self) -> u64 {
        self.graph_rejections.load(Ordering::Relaxed)
    }

    /// The connection under this mirror is known to be gone (its SSH tunnel died): stop sending
    /// and say so now instead of waiting for the next request to time out.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn mark_disconnected(&self, why: &str) {
        if self.connected.swap(false, Ordering::Relaxed) {
            *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
        }
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }
}

impl AgentRuntime {
    /// An empty stand-in for when no graph is shown (loading, no graphs, backend unreachable).
    /// Unlike [`AgentRuntime::start`] it runs nothing: no scheduler, no MCP server, no agents.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn inert() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                graph: Graph::default(),
                graph_rev: 0,
                nodes: HashMap::new(),
                requests: HashMap::new(),
                next_req: 0,
                total_turns: 0,
                total_usage: super::Usage::default(),
                group_turns: HashMap::new(),
                max_total_turns: 200,
                paused: false,
                port: 0,
                backend_budget: None,
                backend_budget_warning: false,
            })),
            version: Arc::new(AtomicU64::new(0)),
            shutdown: Arc::new(AtomicBool::new(true)),
            server: None,
            remote: None,
            #[cfg(test)]
            threads: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// A runtime mirroring graph `graph_id` of the backend `client` talks to. Blocks for the first
    /// snapshot so callers start with real data.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn attach(client: RemoteClient, graph_id: &str) -> anyhow::Result<Self> {
        let binding = Arc::new(Binding {
            client,
            graph_id: graph_id.to_string(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            snapshot_generation: AtomicU64::new(0),
            snapshot_version: AtomicU64::new(0),
            last_error: Mutex::new(None),
            outbox: Mutex::new(Outbox::default()),
            outbox_ready: Condvar::new(),
            sending: AtomicBool::new(false),
            graph_rejections: AtomicU64::new(0),
        });
        let rt = Self {
            state: Arc::new(Mutex::new(State {
                graph: Graph::default(),
                graph_rev: 0,
                nodes: HashMap::new(),
                requests: HashMap::new(),
                next_req: 0,
                total_turns: 0,
                total_usage: super::Usage::default(),
                group_turns: HashMap::new(),
                max_total_turns: 200,
                backend_budget: None,
                backend_budget_warning: false,
                paused: false,
                port: 0,
            })),
            version: Arc::new(AtomicU64::new(0)),
            shutdown: Arc::new(AtomicBool::new(false)),
            server: None,
            remote: Some(binding.clone()),
            #[cfg(test)]
            threads: Arc::new(Mutex::new(Vec::new())),
        };
        let first = binding.client.call("POST", &binding.path("/mirror"), Some(&json!({ "wait_ms": 0 })))?;
        let mut backend_version = rt.apply_mirror(&first);
        binding.connected.store(true, Ordering::Relaxed);
        let sender = rt.clone();
        std::thread::spawn(move || {
            let b = sender.remote.clone().expect("mirror binding");
            // Waits while the backend is unreachable (see `next_job`).
            while let Some((job, graph)) = b.next_job() {
                // A send that never reached the backend (the tunnel just died) is kept and
                // retried, or handed to the next connection; a refusal by the backend is final.
                let lost = match job {
                    Job::Post(rest, body) => match b.post_result(&rest, body.clone()) {
                        Err(e) if is_transport_error(&e) => Some((Job::Post(rest, body), None)),
                        _ => None,
                    },
                    Job::PushGraph => graph.and_then(|(graph, seen_rev)| {
                        sender
                            .send_graph(&b, graph.clone(), seen_rev)
                            .then_some((Job::PushGraph, Some((graph, seen_rev))))
                    }),
                };
                if let Some((job, graph)) = lost {
                    b.requeue_front(job, graph);
                    std::thread::sleep(Duration::from_millis(500));
                }
                b.sending.store(false, Ordering::Relaxed);
            }
        });
        let poller = rt.clone();
        std::thread::spawn(move || {
            let long =
                poller.remote.as_ref().unwrap().client.clone().with_timeout(Duration::from_secs(MIRROR_WAIT_S + 6));
            loop {
                let b = poller.remote.as_ref().unwrap();
                if b.stop.load(Ordering::Relaxed) {
                    break;
                }
                let logs: serde_json::Map<String, Value> =
                    poller.lock().nodes.iter().map(|(id, n)| (id.to_string(), json!(n.log_next_seq()))).collect();
                let body = json!({ "version": backend_version, "wait_ms": MIRROR_WAIT_S * 1000, "logs": logs });
                match long.call("POST", &b.path("/mirror"), Some(&body)) {
                    Ok(v) => {
                        if b.stop.load(Ordering::Relaxed) {
                            break;
                        }
                        backend_version = poller.apply_mirror(&v);
                        if !b.connected.swap(true, Ordering::Relaxed) {
                            *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            poller.bump();
                        }
                    }
                    Err(e) => {
                        if b.connected.swap(false, Ordering::Relaxed) {
                            *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(format!("백엔드 연결 끊김: {e:#}"));
                            poller.bump();
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        });
        Ok(rt)
    }

    /// Takes over what `old` (the same graph, mirrored over a connection that dropped) could
    /// not send yet, so edits and actions made just before a drop still arrive.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn adopt_unsent(&self, old: &AgentRuntime) {
        if let (Some(from), Some(to)) = (&old.remote, &self.remote)
            && from.graph_id == to.graph_id
        {
            from.hand_over(to);
        }
    }

    /// Waits until everything queued for the backend has been sent (tests check the backend
    /// right after an action).
    #[cfg(test)]
    pub fn wait_sent(&self) {
        let Some(b) = &self.remote else { return };
        let deadline = Instant::now() + Duration::from_secs(5);
        while (b.unsent() || b.sending.load(Ordering::Relaxed)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The backend binding, when this runtime is a mirror.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn binding(&self) -> Option<&Arc<Binding>> {
        self.remote.as_ref()
    }

    /// Identifies this mirror's current backend baseline; local runtimes always return zero.
    /// Read alongside usage while holding the runtime state lock for a consistent snapshot.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn snapshot_generation(&self) -> u64 {
        self.remote.as_ref().map_or(0, |binding| binding.snapshot_generation.load(Ordering::Relaxed))
    }

    #[allow(dead_code)]
    pub fn is_mirror(&self) -> bool {
        self.remote.is_some()
    }

    /// Stops following the backend (its agents keep running).
    pub(super) fn detach(&self) {
        if let Some(b) = &self.remote {
            b.stop.store(true, Ordering::Relaxed);
        }
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Queues the editor's graph for the backend; the merged result comes back through the
    /// runtime's version like any other backend change. The editor keeps its edit meanwhile.
    pub(super) fn push_graph(&self, b: &Binding, graph: &mut Graph, seen_rev: &mut u64) {
        self.lock().graph = graph.clone();
        b.enqueue(Job::PushGraph, Some((graph.clone(), *seen_rev)));
    }

    /// Sends one graph (on the sender thread) and adopts the merged result, unless a newer edit
    /// is already queued (that one's answer will be the truth). Returns `true` when the graph
    /// never reached the backend and should be sent again.
    fn send_graph(&self, b: &Binding, graph: Graph, seen_rev: u64) -> bool {
        let body = json!({ "graph": graph, "seen_rev": seen_rev });
        match b.client.call("PUT", &b.path("/graph"), Some(&body)) {
            Ok(v) => {
                *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let (Ok(merged), Some(rev)) =
                    (serde_json::from_value::<Graph>(v["graph"].clone()), v["graph_rev"].as_u64())
                else {
                    return false;
                };
                if b.graph_waiting() {
                    return false;
                }
                let mut s = self.lock();
                if rev >= s.graph_rev {
                    s.graph = merged;
                    s.graph_rev = rev;
                }
                drop(s);
                self.bump();
                false
            }
            Err(e) => {
                *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("그래프 저장 실패: {e:#}"));
                let transport = is_transport_error(&e);
                if !transport {
                    b.graph_rejections.fetch_add(1, Ordering::Relaxed);
                }
                self.bump();
                transport
            }
        }
    }

    /// Folds one mirror response into the local state. Returns the backend's version.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    fn apply_mirror(&self, v: &Value) -> u64 {
        let mut s = self.lock();
        let version = v["version"].as_u64().unwrap_or(0);
        if let Some(binding) = &self.remote {
            if binding.snapshot_generation.load(Ordering::Relaxed) == 0
                || !binding.connected.load(Ordering::Relaxed)
                || version < binding.snapshot_version.load(Ordering::Relaxed)
            {
                binding.snapshot_generation.fetch_add(1, Ordering::Relaxed);
            }
            binding.snapshot_version.store(version, Ordering::Relaxed);
        }
        let rev = v["graph_rev"].as_u64().unwrap_or(0);
        if rev >= s.graph_rev
            && let Ok(g) = serde_json::from_value::<Graph>(v["graph"].clone())
        {
            s.graph = g;
            s.graph_rev = rev;
        }
        s.paused = v["paused"].as_bool().unwrap_or(false);
        s.total_turns = v["total_turns"].as_u64().unwrap_or(0) as u32;
        s.total_usage = serde_json::from_value(v["total_usage"].clone()).unwrap_or_default();
        // Every client computes its guardrails from the same mirrored limits and usage.
        s.backend_budget = None;
        s.backend_budget_warning = false;
        s.max_total_turns = v["max_total_turns"].as_u64().unwrap_or(200) as u32;
        s.group_turns = serde_json::from_value(v["group_turns"].clone()).unwrap_or_default();
        if let Ok(reqs) = serde_json::from_value::<Vec<Request>>(v["requests"].clone()) {
            s.next_req = reqs.iter().map(|r| r.id).max().unwrap_or(0);
            s.requests = reqs.into_iter().map(|r| (r.id, r)).collect();
        }
        let mut seen = Vec::new();
        for n in v["nodes"].as_array().into_iter().flatten() {
            let Some(id) = n["id"].as_u64() else { continue };
            seen.push(id);
            let st = s.nodes.entry(id).or_insert_with(|| NodeState::new(String::new()));
            st.status = Status::from_label(n["status"].as_str().unwrap_or("idle"));
            st.turns = n["turns"].as_u64().unwrap_or(0) as u32;
            let u = &n["usage"];
            st.usage.input_tokens = u["input_tokens"].as_u64().unwrap_or(0);
            st.usage.output_tokens = u["output_tokens"].as_u64().unwrap_or(0);
            st.usage.cost_usd = u["cost_usd"].as_f64().unwrap_or(0.0);
            st.usage.has_usage = u["has_usage"].as_bool().unwrap_or(false);
            st.usage.has_cost = u["has_cost"].as_bool().unwrap_or(false);
            st.active = n["active"].as_u64();
            st.session_id = n["session_id"].as_str().map(String::from);
            st.mirror_queued = n["queued"].as_u64().unwrap_or(0) as usize;
            st.inbox = serde_json::from_value(n["inbox"].clone()).unwrap_or_default();
            if n["inbox"].is_array() {
                st.mirror_queued = 0;
            }
            st.current = serde_json::from_value(n["current"].clone()).unwrap_or_default();
            st.dropped_entries = n["dropped_entries"].as_u64().unwrap_or(0);
            st.resumed = n["resumed"].as_bool().unwrap_or(false);
            st.failure_kind = serde_json::from_value(n["failure_kind"].clone()).unwrap_or_default();
            st.quota_retry_at_ms = n["quota_retry_at_ms"].as_i64();
            st.retry = serde_json::from_value(n["retry"].clone()).unwrap_or_default();
            st.draft = serde_json::from_value(n["draft"].clone()).unwrap_or_default();
            if let Some(first) = n["first_seq"].as_u64() {
                st.log.retain(|e| e.seq >= first);
            }
            let idle = Duration::from_millis(n["idle_ms"].as_u64().unwrap_or(0));
            st.last_activity = Instant::now().checked_sub(idle).unwrap_or_else(Instant::now);
            let entries: Vec<LogEntry> = serde_json::from_value(n["log"].clone()).unwrap_or_default();
            if n["reset"].as_bool().unwrap_or(false) {
                st.log = entries;
            } else {
                let next = st.log.last().map_or(0, |l| l.seq + 1);
                st.log.extend(entries.into_iter().filter(|e| e.seq >= next));
            }
            if st.log.len() > MAX_MIRROR_LOG {
                let drop_n = st.log.len() - MAX_MIRROR_LOG;
                st.log.drain(..drop_n);
            }
            st.next_seq = n["next_seq"].as_u64().unwrap_or_else(|| st.log.last().map_or(0, |e| e.seq + 1));
        }
        s.nodes.retain(|id, _| seen.contains(id));
        drop(s);
        self.bump();
        version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(graph_id: &str) -> Binding {
        Binding {
            client: RemoteClient::new(1, "t".into()),
            graph_id: graph_id.into(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(true),
            snapshot_generation: AtomicU64::new(0),
            snapshot_version: AtomicU64::new(0),
            last_error: Mutex::new(None),
            outbox: Mutex::new(Outbox::default()),
            outbox_ready: Condvar::new(),
            sending: AtomicBool::new(false),
            graph_rejections: AtomicU64::new(0),
        }
    }

    fn graph(name: &str) -> Graph {
        Graph { workspace: name.into(), ..Graph::default() }
    }

    fn usage_snapshot(version: u64, tokens: u64) -> Value {
        let mut graph = graph("snapshot");
        let id = graph.add_agent(crate::model::Runtime::ClaudeCli, 0.0, 0.0);
        graph.limits.max_tokens = 1000;
        graph.limits.max_cost_usd = 0.0;
        json!({
            "version": version,
            "graph_rev": version,
            "graph": graph,
            "total_turns": 0,
            "total_usage": { "input_tokens": tokens, "has_usage": true },
            "max_total_turns": 200,
            "requests": [],
            "nodes": [{
                "id": id,
                "status": "idle",
                "next_seq": 501,
                "log": [{ "seq": 500, "time": "12:00:00", "kind": "System", "text": "before reset" }],
            }],
            "budget_fraction": 99.0,
            "budget_warning": true,
        })
    }

    #[test]
    fn snapshot_generation_tracks_backend_baselines_without_treating_log_resets_as_reconnects() {
        let mut rt = AgentRuntime::inert();
        assert_eq!(rt.snapshot_generation(), 0, "a local runtime has no backend baseline");
        let binding = Arc::new(binding("g"));
        binding.connected.store(false, Ordering::Relaxed);
        rt.remote = Some(binding.clone());
        assert_eq!(rt.snapshot_generation(), 0);

        assert_eq!(rt.apply_mirror(&usage_snapshot(100, 900)), 100);
        {
            let s = rt.lock();
            // The UI reads generation and usage under this same lock, even for an initially high baseline.
            assert_eq!(rt.snapshot_generation(), 1);
            assert_eq!(binding.snapshot_version.load(Ordering::Relaxed), 100);
            assert_eq!(s.total_usage.input_tokens, 900);
            assert_eq!(s.budget_fraction(), Some(0.9), "ignore the backend's bogus 99.0 fraction");
            assert!(s.backend_budget.is_none());
            assert!(!s.backend_budget_warning);
        }
        binding.connected.store(true, Ordering::Relaxed);

        rt.apply_mirror(&usage_snapshot(101, 950));
        assert_eq!(rt.snapshot_generation(), 1, "an ordinary poll keeps the baseline");
        let mut reset = usage_snapshot(102, 1000);
        reset["nodes"][0]["reset"] = json!(true);
        reset["nodes"][0]["first_seq"] = json!(0);
        reset["nodes"][0]["next_seq"] = json!(1);
        reset["nodes"][0]["log"] = json!([{ "seq": 0, "time": "12:00:01", "kind": "System", "text": "after reset" }]);
        rt.apply_mirror(&reset);
        {
            let s = rt.lock();
            assert_eq!(rt.snapshot_generation(), 1, "a log reset must not hide a real budget crossing");
            assert_eq!(s.budget_fraction(), Some(1.0));
            let node = s.nodes.values().next().unwrap();
            assert_eq!(node.log.len(), 1);
            assert_eq!(node.log[0].text, "after reset");
            assert_eq!(node.log_next_seq(), 1);
        }

        binding.mark_disconnected("test reconnect");
        assert_eq!(rt.snapshot_generation(), 1, "a drop alone does not apply a new usage snapshot");
        rt.apply_mirror(&usage_snapshot(103, 1500));
        {
            let s = rt.lock();
            assert_eq!(rt.snapshot_generation(), 2);
            assert_eq!(s.total_usage.input_tokens, 1500);
            assert_eq!(s.budget_fraction(), Some(1.5));
        }
        binding.connected.store(true, Ordering::Relaxed);
        rt.apply_mirror(&usage_snapshot(104, 1600));
        assert_eq!(rt.snapshot_generation(), 2);

        rt.apply_mirror(&usage_snapshot(2, 800));
        {
            let s = rt.lock();
            assert_eq!(rt.snapshot_generation(), 3, "a backend version rollback establishes a new baseline");
            assert_eq!(binding.snapshot_version.load(Ordering::Relaxed), 2);
            assert_eq!(s.total_usage.input_tokens, 800);
            assert_eq!(s.budget_fraction(), Some(0.8));
        }
        rt.apply_mirror(&usage_snapshot(2, 850));
        assert_eq!(rt.snapshot_generation(), 3, "equal backend versions do not create a new baseline");
    }

    #[test]
    fn graph_pushes_coalesce_and_actions_keep_their_order() {
        let b = binding("g");
        b.enqueue(Job::PushGraph, Some((graph("a"), 1)));
        b.post("/node/1/stop", json!({}));
        b.enqueue(Job::PushGraph, Some((graph("b"), 1)));
        b.enqueue(Job::PushGraph, Some((graph("c"), 2)));
        // One push (with the newest graph), then the stop.
        let (job, g) = b.next_job().unwrap();
        assert!(matches!(job, Job::PushGraph));
        assert_eq!(g.unwrap().0.workspace, "c");
        let (job, g) = b.next_job().unwrap();
        assert!(matches!(job, Job::Post(ref p, _) if p == "/node/1/stop"));
        assert!(g.is_none());
        assert!(!b.unsent());
    }

    #[test]
    fn unsent_work_moves_to_the_next_connection_ahead_of_newer_work() {
        let (old, new) = (binding("g"), Arc::new(binding("g")));
        old.post("/node/1/stop", json!({}));
        old.enqueue(Job::PushGraph, Some((graph("edit"), 3)));
        new.post("/node/2/reset", json!({}));
        old.hand_over(&new);
        assert!(!old.unsent());
        let (first, _) = new.next_job().unwrap();
        assert!(matches!(first, Job::Post(ref p, _) if p == "/node/1/stop"));
        let (second, g) = new.next_job().unwrap();
        assert!(matches!(second, Job::PushGraph));
        assert_eq!(g.unwrap().0.workspace, "edit");
        let (third, _) = new.next_job().unwrap();
        assert!(matches!(third, Job::Post(ref p, _) if p == "/node/2/reset"));
    }

    #[test]
    fn a_send_that_fails_after_the_handover_follows_to_the_new_connection() {
        let (old, new) = (binding("g"), Arc::new(binding("g")));
        old.post("/node/1/stop", json!({}));
        // The sender took the stop, then the tunnel died; the handover happens meanwhile.
        let (in_flight, _) = old.next_job().unwrap();
        old.hand_over(&new);
        old.requeue_front(in_flight, None);
        assert!(!old.unsent(), "nothing may be left behind on the dead connection");
        let (job, _) = new.next_job().unwrap();
        assert!(matches!(job, Job::Post(ref p, _) if p == "/node/1/stop"));
    }

    /// The reconnect path end to end over real HTTP: edits made while the backend is gone are
    /// held, handed to the mirror of the new connection (as the app does after a reconnect,
    /// `adopt_unsent`), and arrive.
    #[test]
    fn edits_made_while_the_backend_is_gone_arrive_after_reconnecting() {
        use crate::model::Runtime;
        use crate::remote::{RemoteClient, RemoteServer};

        let dir = std::env::temp_dir().join(format!("aig-reconnect-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let store = crate::store::Store::in_dir(dir.clone());
        let mut index = crate::store::StoreIndex::default();
        let mut g = Graph::default();
        let node = g.add_agent(Runtime::ClaudeCli, 0.0, 0.0);
        g.node_mut(node).unwrap().max_turns = 0; // never launches a CLI
        let meta =
            store.create_graph(&mut index, "", "t", &crate::model::Project { graph: g, ..Default::default() }).unwrap();
        let hub = crate::daemon::Hub::open(store).unwrap();
        let backend_rt = hub.graph(&meta.id).unwrap().rt.clone();
        let first = RemoteServer::start("127.0.0.1:0", None, hub.clone()).unwrap();
        let token = first.token().to_string();
        let old = AgentRuntime::attach(RemoteClient::new(first.port(), token.clone()), &meta.id).unwrap();

        // The connection dies (the tunnel's server side goes away), then the user edits.
        first.stop();
        let mut edited = old.lock().graph.clone();
        let mut rev = old.lock().graph_rev;
        let second = edited.add_agent(Runtime::CodexCli, 100.0, 0.0);
        edited.node_mut(second).unwrap().name = "made-offline".into();
        old.sync_editor(&mut edited, &mut rev);
        old.set_archived(node, true);
        let b = old.binding().unwrap().clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        // The sender tried, found nobody, and kept both for later.
        while (b.is_connected() || b.sending.load(Ordering::Relaxed)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!b.is_connected(), "a dead backend must be noticed");
        assert!(b.unsent(), "the edit and the action must be held, not dropped");
        assert!(backend_rt.lock().graph.node(second).is_none());

        // Reconnect: a new server (another port, as a new tunnel has), a new mirror, the handover.
        let again = RemoteServer::start("127.0.0.1:0", Some(token.clone()), hub.clone()).unwrap();
        let new = AgentRuntime::attach(RemoteClient::new(again.port(), token), &meta.id).unwrap();
        new.adopt_unsent(&old);
        old.shutdown();
        new.wait_sent();

        let s = backend_rt.lock();
        assert!(s.graph.node(second).is_some_and(|n| n.name == "made-offline"), "the offline edit arrived");
        assert!(s.graph.node(node).is_some_and(|n| n.archived), "the offline action arrived");
        drop(s);
        new.shutdown();
        again.stop();
        hub.shutdown();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_undelivered_job_goes_back_first_without_beating_a_newer_graph() {
        let b = binding("g");
        b.post("/node/2/reset", json!({}));
        b.enqueue(Job::PushGraph, Some((graph("newer"), 4)));
        // The stop and an older graph push failed on a dead tunnel.
        b.requeue_front(Job::Post("/node/1/stop".into(), json!({})), None);
        b.requeue_front(Job::PushGraph, Some((graph("older"), 3)));
        let (first, _) = b.next_job().unwrap();
        assert!(matches!(first, Job::Post(ref p, _) if p == "/node/1/stop"));
        let (_, _) = b.next_job().unwrap();
        let (push, g) = b.next_job().unwrap();
        assert!(matches!(push, Job::PushGraph));
        assert_eq!(g.unwrap().0.workspace, "newer", "a retried push must not replace a newer edit");
    }

    #[test]
    fn transport_failures_are_retried_but_backend_refusals_are_not() {
        let io =
            anyhow::Error::new(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset")).context("메시지");
        assert!(is_transport_error(&io));
        let cut_off = anyhow::anyhow!("PUT /graph: invalid JSON response").context("메시지");
        assert!(is_transport_error(&cut_off), "a reply cut off by a dying server was never answered");
        let refused = anyhow::Error::new(RemoteApiError::refused(409, "보관한 에이전트예요")).context("메시지");
        assert!(!is_transport_error(&refused));
    }

    #[test]
    fn a_closed_mirror_still_delivers_what_was_queued() {
        let b = binding("g");
        b.post("/stop_all", json!({}));
        b.stop.store(true, Ordering::Relaxed);
        assert!(b.next_job().is_some(), "a stop right before switching graphs must still go out");
        assert!(b.next_job().is_none());
    }

    #[test]
    fn an_inert_runtime_runs_nothing() {
        let rt = AgentRuntime::inert();
        assert!(rt.is_shutdown());
        assert!(rt.binding().is_none());
        assert!(rt.lock().graph.nodes.is_empty());
    }
}
