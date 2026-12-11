//! A runtime that mirrors a graph running in a backend (local daemon or a remote PC through an
//! SSH tunnel). Its [`State`] is filled from the backend's long-poll `mirror` endpoint, so the
//! desktop UI reads it exactly like a local runtime; actions are forwarded over HTTP. Closing a
//! mirror never stops the backend's agents.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::model::Graph;
use crate::remote::{RemoteApiError, RemoteClient};

use super::types::{LogEntry, NodeState, Request, Status};
use super::{AgentRuntime, State};

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
const MAX_MIRROR_LOG: usize = 4000;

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
    last_error: Mutex<Option<String>>,
}

impl Binding {
    fn path(&self, rest: &str) -> String {
        format!("/api/g/{}{rest}", self.graph_id)
    }

    /// POSTs an action; failures are remembered for the UI instead of panicking the caller.
    pub(super) fn post(&self, rest: &str, body: Value) -> Option<Value> {
        self.post_result(rest, body).ok()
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
                Err(anyhow::anyhow!(message))
            }
        }
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }
}

impl AgentRuntime {
    /// A runtime mirroring graph `graph_id` of the backend `client` talks to. Blocks for the first
    /// snapshot so callers start with real data.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn attach(client: RemoteClient, graph_id: &str) -> anyhow::Result<Self> {
        let binding = Arc::new(Binding {
            client,
            graph_id: graph_id.to_string(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            last_error: Mutex::new(None),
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
        let poller = rt.clone();
        std::thread::spawn(move || {
            let long = poller.remote.as_ref().unwrap().client.clone().with_timeout(Duration::from_secs(35));
            loop {
                let b = poller.remote.as_ref().unwrap();
                if b.stop.load(Ordering::Relaxed) {
                    break;
                }
                let logs: serde_json::Map<String, Value> = poller
                    .lock()
                    .nodes
                    .iter()
                    .map(|(id, n)| (id.to_string(), json!(n.log_next_seq())))
                    .collect();
                let body = json!({ "version": backend_version, "wait_ms": 20_000, "logs": logs });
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

    /// The backend binding, when this runtime is a mirror.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn binding(&self) -> Option<&Arc<Binding>> {
        self.remote.as_ref()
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

    /// Sends the editor's graph to the backend and adopts the merged result.
    pub(super) fn push_graph(&self, b: &Binding, graph: &mut Graph, seen_rev: &mut u64) {
        let body = json!({ "graph": graph, "seen_rev": *seen_rev });
        match b.client.call("PUT", &b.path("/graph"), Some(&body)) {
            Ok(v) => {
                let (Ok(merged), Some(rev)) = (serde_json::from_value::<Graph>(v["graph"].clone()), v["graph_rev"].as_u64())
                else {
                    return;
                };
                *graph = merged.clone();
                *seen_rev = rev;
                let mut s = self.lock();
                if rev >= s.graph_rev {
                    s.graph = merged;
                    s.graph_rev = rev;
                }
                drop(s);
                *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.bump();
            }
            Err(e) => {
                *b.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("그래프 저장 실패: {e:#}"));
                // Keep the edit locally so the UI doesn't jump back.
                self.lock().graph = graph.clone();
                self.bump();
            }
        }
    }

    /// Folds one mirror response into the local state. Returns the backend's version.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    fn apply_mirror(&self, v: &Value) -> u64 {
        let mut s = self.lock();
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
            if n["inbox"].is_array() { st.mirror_queued = 0; }
            st.current = serde_json::from_value(n["current"].clone()).unwrap_or_default();
            st.dropped_entries = n["dropped_entries"].as_u64().unwrap_or(0);
            st.resumed = n["resumed"].as_bool().unwrap_or(false);
            st.failure_kind = serde_json::from_value(n["failure_kind"].clone()).unwrap_or_default();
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
        v["version"].as_u64().unwrap_or(0)
    }
}
