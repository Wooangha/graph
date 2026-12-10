//! Agent runtime: per-node inboxes, request/reply bookkeeping, CLI/ACP turns, timeouts.
//!
//! Rules (see SPEC.md §3):
//! - One turn at a time per node; each turn handles exactly one inbox item.
//! - A request sent during a turn is a child of that turn's active request.
//! - A turn that ends without `reply_message` auto-replies with its last text,
//!   but only when its request has no pending children; otherwise the node waits.
//! - Timeouts count only while running. Replies to closed requests are late replies:
//!   logged, never enqueued.

mod acp;
mod cli;
mod scheduler;
mod state;
mod timeline;
mod tools;
mod types;

#[cfg(test)]
mod tests;

pub use state::State;
pub use timeline::{build_request_tree, format_duration_ms};
#[allow(unused_imports)]
pub use types::Usage;
pub use types::{LogEntry, LogKind, NodeState, Party, ReqId, Request, RequestStatus, Status};

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::model::{Graph, Project};

use types::InboxItem;

/// Graph MCP tool names exposed to agents.
const OUR_TOOLS: [&str; 7] = [
    "list_peers",
    "send_message",
    "reply_message",
    "post_group",
    "add_member",
    "spawn_node",
    "archive_node",
];

#[derive(Clone)]
pub struct AgentRuntime {
    state: Arc<Mutex<State>>,
    version: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    server: Option<Arc<tiny_http::Server>>,
    #[cfg(test)]
    threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
}

impl AgentRuntime {
    pub fn start() -> anyhow::Result<Self> {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("{e}"))?);
        let port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(0);
        let rt = Self {
            state: Arc::new(Mutex::new(State {
                graph: Graph::default(),
                graph_rev: 0,
                nodes: HashMap::new(),
                requests: HashMap::new(),
                next_req: 0,
                total_turns: 0,
                group_turns: HashMap::new(),
                max_total_turns: 200,
                port,
            })),
            version: Arc::new(AtomicU64::new(0)),
            shutdown: Arc::new(AtomicBool::new(false)),
            server: Some(server.clone()),
            #[cfg(test)]
            threads: Arc::new(Mutex::new(Vec::new())),
        };
        let mcp_rt = rt.clone();
        let mcp_handle = std::thread::spawn(move || crate::mcp::serve(server, mcp_rt));
        let sched = rt.clone();
        let sched_handle = std::thread::spawn(move || sched.scheduler_loop());
        #[cfg(test)]
        {
            let mut threads = rt.threads.lock().unwrap();
            threads.push(mcp_handle);
            threads.push(sched_handle);
        }
        #[cfg(not(test))]
        {
            let _ = (mcp_handle, sched_handle);
        }
        Ok(rt)
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    /// Stops all running agents and terminates this runtime's background scheduler and MCP server.
    pub fn shutdown(&self) {
        self.stop_all();
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(srv) = &self.server {
            srv.unblock();
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    /// Mirrors the editor's graph into the runtime. Session ids stay runtime-owned.
    pub fn sync_graph(&self, graph: &Graph) {
        let mut s = self.lock();
        sync_graph_locked(&mut s, graph);
    }

    /// Pushes the editor's graph after first folding in anything the runtime changed on its own
    /// since `seen_rev`, so a user edit never wipes an agent-created node.
    /// Runs under a single lock so no runtime mutation can race between absorb and sync.
    pub fn sync_editor(&self, graph: &mut Graph, seen_rev: &mut u64) {
        let mut s = self.lock();
        if s.graph_rev != *seen_rev {
            graph.absorb(&s.graph);
            *seen_rev = s.graph_rev;
        }
        sync_graph_locked(&mut s, graph);
    }

    /// Returns a cloned graph if the runtime mutated it (e.g. via `spawn_node` or `archive_node`)
    /// since `seen_rev`.
    pub fn take_graph_update(&self, seen_rev: &mut u64) -> Option<Graph> {
        let s = self.lock();
        if s.graph_rev != *seen_rev {
            *seen_rev = s.graph_rev;
            Some(s.graph.clone())
        } else {
            None
        }
    }

    pub fn load_project(&self, project: &Project) -> u64 {
        let mut s = self.lock();
        for n in s.nodes.values() {
            if let Some(p) = &n.process {
                p.lock().unwrap().kill().ok();
            }
        }
        s.nodes.clear();
        s.requests.clear();
        s.graph = project.graph.clone();
        s.graph_rev += 1;
        let rev = s.graph_rev;
        s.max_total_turns = project.graph.limits.max_total_turns.max(1);
        s.total_turns = 0;
        s.group_turns.clear();

        let now_ms = chrono::Local::now().timestamp_millis();
        let mut max_req_id = 0u64;
        for mut req in project.requests.clone() {
            if req.open {
                interrupt_request(&mut req, now_ms);
            }
            max_req_id = max_req_id.max(req.id);
            s.requests.insert(req.id, req);
        }
        s.next_req = max_req_id;

        for n in &project.graph.nodes {
            let mut st = NodeState::new(new_token());
            st.session_id = n.session_id.clone();
            st.first_turn_done = n.session_id.is_some();
            st.status = if n.archived { Status::Archived } else { Status::Idle };
            st.log = project.logs.get(&n.id).cloned().unwrap_or_default();
            for (i, e) in st.log.iter_mut().enumerate() {
                e.seq = i as u64;
            }
            if st.log.last().is_some_and(|l| l.kind != LogKind::System || !l.text.starts_with("──")) {
                st.push_log(
                    LogKind::System,
                    "── 프로젝트를 다시 열었어요. 진행 중이던 요청은 중단(interrupted)됐어요. ──",
                );
            }
            s.nodes.insert(n.id, st);
        }
        drop(s);
        self.bump();
        rev
    }

    /// The graph with session ids filled in, plus logs and request timeline — for saving.
    pub fn snapshot(&self, graph: &Graph) -> Project {
        let s = self.lock();
        let mut graph = graph.clone();
        let mut logs = HashMap::new();
        for n in &mut graph.nodes {
            if let Some(st) = s.nodes.get(&n.id) {
                n.session_id = st.session_id.clone();
                logs.insert(n.id, st.log.clone());
            }
        }
        let mut requests: Vec<Request> = s.requests.values().cloned().collect();
        requests.sort_by_key(|r| r.id);
        Project { graph, logs, requests }
    }

    /// A chat message from the user to any node (edges don't apply to the user).
    pub fn user_message(&self, node: u64, text: String) {
        let mut s = self.lock();
        if s.graph.node(node).is_some_and(|n| n.archived) {
            s.log(
                node,
                LogKind::Error,
                "보관된(archived) 에이전트에는 메시지를 보낼 수 없어요. 먼저 복원해 주세요.",
            );
            drop(s);
            self.bump();
            return;
        }
        // Reset turn budgets when starting a fresh task while the graph is idle.
        let any_active = s.nodes.values().any(|n| n.status == Status::Running || !n.inbox.is_empty())
            || s.requests.values().any(|r| r.open);
        if !any_active {
            s.total_turns = 0;
            s.group_turns.clear();
            for n in s.nodes.values_mut() {
                n.turns = 0;
                if n.status == Status::Error {
                    n.status = Status::Idle;
                }
            }
        } else if let Some(n) = s.nodes.get_mut(&node)
            && n.status == Status::Error
        {
            n.status = Status::Idle;
        }
        s.log(node, LogKind::UserIn, text.clone());
        s.new_request(Party::User, node, text, None);
        drop(s);
        self.bump();
    }

    /// Stops `node` and cascades to all dynamically spawned descendants (SPEC §5).
    pub fn stop_node(&self, node: u64) {
        let mut s = self.lock();
        stop_node_locked(&mut s, node);
        drop(s);
        self.bump();
    }

    /// Kill all processes, drop all queued messages, close every open request.
    pub fn stop_all(&self) {
        let mut s = self.lock();
        let now_ms = chrono::Local::now().timestamp_millis();
        for n in s.nodes.values_mut() {
            n.inbox.clear();
            if n.status == Status::Running || n.process.is_some() {
                n.kill_reason = Some("stopped");
                if let Some(p) = &n.process {
                    p.lock().unwrap().kill().ok();
                }
            }
            n.push_log(LogKind::System, "■ 전체 정지");
        }
        for r in s.requests.values_mut() {
            if r.open {
                interrupt_request(r, now_ms);
            }
        }
        let ids: Vec<u64> = s.nodes.keys().copied().collect();
        for id in ids {
            let archived = s.graph.node(id).is_some_and(|n| n.archived);
            if let Some(n) = s.nodes.get_mut(&id)
                && n.status != Status::Running
            {
                n.status = if archived { Status::Archived } else { Status::Idle };
            }
        }
        drop(s);
        self.bump();
    }

    pub fn reset_session(&self, node: u64) {
        let mut s = self.lock();
        if let Some(n) = s.nodes.get_mut(&node) {
            n.session_id = None;
            n.first_turn_done = false;
            n.push_log(LogKind::System, "세션을 초기화했어요. 다음 턴은 새 대화로 시작해요.");
        }
        drop(s);
        self.bump();
    }

    pub fn reset_all_sessions(&self) {
        let mut s = self.lock();
        for n in s.nodes.values_mut() {
            n.session_id = None;
            n.first_turn_done = false;
            n.push_log(LogKind::System, "모든 세션을 초기화했어요.");
        }
        drop(s);
        self.bump();
    }

    pub fn clear_log(&self, node: u64) {
        let mut s = self.lock();
        if let Some(n) = s.nodes.get_mut(&node) {
            n.log.clear();
        }
        drop(s);
        self.bump();
    }

    pub fn clear_completed_requests(&self) {
        let mut s = self.lock();
        s.requests.retain(|_, r| r.open);
        drop(s);
        self.bump();
    }

    pub fn set_archived(&self, node: u64, archived: bool) {
        let mut s = self.lock();
        if let Some(cfg) = s.graph.node_mut(node) {
            cfg.archived = archived;
            s.graph_rev += 1;
        }
        if archived {
            stop_node_locked(&mut s, node);
        }
        if let Some(st) = s.nodes.get_mut(&node) {
            if st.status != Status::Running {
                st.status = if archived { Status::Archived } else { Status::Idle };
            }
            st.push_log(
                LogKind::System,
                if archived { "에이전트를 보관(archived)했어요." } else { "에이전트를 복원했어요." },
            );
        }
        drop(s);
        self.bump();
    }
}

fn interrupt_request(req: &mut Request, now_ms: i64) {
    req.open = false;
    req.pending = 0;
    req.status = RequestStatus::Interrupted;
    if req.finished_ms.is_none() {
        req.finished_ms = Some(now_ms);
    }
}

fn sync_graph_locked(s: &mut State, graph: &Graph) {
    s.graph = graph.clone();
    s.max_total_turns = graph.limits.max_total_turns.max(1);
    for n in &graph.nodes {
        let st = s.nodes.entry(n.id).or_insert_with(|| NodeState::new(new_token()));
        if st.status != Status::Running {
            if n.archived {
                st.status = Status::Archived;
            } else if st.status == Status::Archived {
                st.status = Status::Idle;
            }
        }
    }
    let gone: Vec<u64> = s.nodes.keys().copied().filter(|id| graph.node(*id).is_none()).collect();
    for id in gone {
        remove_deleted_node(s, id);
    }
    let ids: Vec<u64> = s.nodes.keys().copied().collect();
    for id in ids {
        s.refresh_status(id);
    }
}

fn remove_deleted_node(s: &mut State, id: u64) {
    // Fail open requests targeting the deleted node so senders don't stay stuck Waiting.
    let open_to_gone: Vec<ReqId> =
        s.requests.values().filter(|r| r.open && r.to == id).map(|r| r.id).collect();
    for rid in open_to_gone {
        s.deliver_reply(rid, "[system_error] 대상 에이전트가 삭제됐어요".into(), true);
    }
    let now_ms = chrono::Local::now().timestamp_millis();
    for r in s.requests.values_mut() {
        if r.open && r.from == Party::Node(id) {
            interrupt_request(r, now_ms);
        }
    }
    if let Some(n) = s.nodes.remove(&id)
        && let Some(p) = n.process
    {
        p.lock().unwrap().kill().ok();
    }
}

fn stop_node_locked(s: &mut State, node: u64) {
    let mut targets = vec![node];
    targets.extend(s.graph.spawned_descendants(node));
    let cascade_count = targets.len().saturating_sub(1);
    for &target in &targets {
        let mut was_running = false;
        if let Some(n) = s.nodes.get_mut(&target) {
            n.inbox.clear();
            if n.status == Status::Running || n.process.is_some() {
                was_running = true;
                n.kill_reason = Some("stopped");
                if let Some(p) = &n.process {
                    p.lock().unwrap().kill().ok();
                }
            } else {
                n.push_log(LogKind::System, "■ 중지됨");
            }
        }
        // If the node was waiting (not running), fail its open requests immediately so callers wake up.
        if !was_running {
            let open_reqs: Vec<ReqId> =
                s.requests.values().filter(|r| r.open && r.to == target).map(|r| r.id).collect();
            for rid in open_reqs {
                s.deliver_reply(rid, "[system_error] 사용자가 중지했어요".into(), true);
            }
        }
    }
    if cascade_count > 0 {
        s.log(node, LogKind::System, format!("■ 하위 생성 에이전트 {cascade_count}개도 함께 중지했어요"));
    }
    let ids: Vec<u64> = s.nodes.keys().copied().collect();
    for id in ids {
        s.refresh_status(id);
    }
}

fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for _ in 0..2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

fn short(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() > max {
        s.chars().take(max).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}
