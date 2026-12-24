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
mod ask;
mod blocks;
pub mod change_gate;
mod cli;
mod codex_guard;
mod family;
mod graph_change;
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub mod left;
mod limit_notice;
mod log_fold;
pub use acp::names_web_tool;
pub use family::Family;
#[allow(unused_imports)]
pub use graph_change::{ChangeAuthor, ChangeSource, GraphChange, GraphHistory, MAX_GRAPH_CHANGES, SaveResult};
#[allow(unused_imports)]
pub use limit_notice::{LONG_BLOCK_MS, quota_waiting, waits_long};
mod graph_edit;
mod graph_edits;
#[allow(unused_imports)]
pub use graph_edits::UndoError;
#[cfg(feature = "gui")]
pub(crate) use graph_edits::object_particle;
pub(crate) use graph_edits::subject_particle;
mod graph_merge;
pub(crate) use graph_merge::{EditorChange, RESERVED_IDS, Received};
pub mod cli_jobs;
pub mod defaults;
mod defaults_read;
pub(crate) use cli::{clean_stale_turn_files, set_turn_files_root};
mod drawing_notes;
pub use drawing_notes::DrawingTold;
#[cfg(test)]
mod drawing_notes_tests;
pub mod guard_notes;
pub mod health;
mod mirror;
mod models_seen;
pub use models_seen::{MODELS_SEEN_FILE, ModelsSeen};
mod outside;
pub use outside::{held_agents, limited_agents, waits_only_outside};
mod pending;
pub use pending::waiting_inbox;
mod proc;
pub(crate) use proc::{ProcessTree, kill_all_turns, pid_alive, tree_command};
mod saving;
mod scheduler;
mod slots;
mod standin;
pub use standin::{ReadySource, standin_offer};
mod standin_engine;
pub use standin::{RuntimeUsage, Standin, StandinBlock};
pub(crate) use standin::{known_standins, known_usage_by_runtime};
mod state;
mod steer;
#[cfg_attr(not(feature = "gui"), allow(unused_imports))]
pub use steer::{SavedSteer, SteerOutcome, SteerRefusal, steer_allowed};
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
mod timeline;
mod title;
pub use title::{REPLY_CHARS, TITLE_CHARS, first_line, first_of_reply, given_title, title_of};
mod tools;
mod trimmed;
mod types;

#[cfg(test)]
mod ask_followup_tests;
#[cfg(test)]
mod ask_tests;
#[cfg(test)]
mod block_tests;
#[cfg(test)]
mod cancel_tests;
#[cfg(test)]
mod cost_tests;
#[cfg(test)]
mod defaults_tests;
#[cfg(test)]
mod graph_edit_tests;
#[cfg(test)]
mod graph_edits_tests;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod limit_tests;
#[cfg(test)]
mod models_seen_tests;
#[cfg(test)]
mod no_sandbox_tests;
#[cfg(test)]
mod notice_tests;
#[cfg(test)]
mod outside_tests;
#[cfg(test)]
mod pending_tests;
#[cfg(test)]
mod reply_rule_tests;
#[cfg(test)]
mod resume_tests;
#[cfg(test)]
mod save_guard_tests;
#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod setup_notice_tests;
#[cfg(test)]
mod standin_engine_tests;
#[cfg(test)]
mod standin_settings_tests;
#[cfg(test)]
mod steer_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod timeline_tests;
#[cfg(test)]
mod unlimited_tests;

// The app's activity log reads and folds the log with these too (reply-rules spec 5.2).
pub use log_fold::{FoldKind, FoldMark, fold_marks};
#[cfg_attr(not(feature = "gui"), allow(unused_imports))]
pub use log_fold::{Piece, Step, fold_marks_in, log_pieces, pair_steps, reply_body};
pub use mirror::OlderPage;
pub use saving::{LogFileInfo, SaveBatch, SaveState, number_legacy_log};
pub use state::State;
pub use timeline::{JoinedMessages, retryable_request};
#[cfg(any(feature = "gui", test))]
pub use timeline::{build_request_tree, format_duration_ms, subtree_cost_gaps, subtree_usage};
#[cfg_attr(not(feature = "gui"), allow(unused_imports))]
pub use trimmed::{KEEP_ENTRIES, KEEP_TEXT_BYTES, Trimmed};
#[allow(unused_imports)]
pub use types::{
    Ask, AskOption, AskOutcome, ClaudeCostBaseline, InboxItem, KillReason, LogEntry, LogKind, MessageReceipt,
    NodeState, Notice, Party, PeerList, ReqId, Request, RequestStatus, RetryState, SavedQueue, Status,
};
#[allow(unused_imports)]
pub use types::{GraphEditLine, MAX_LOG_ENTRIES, TOOL_FAILED, Usage, drop_superseded};

use types::LogMeta;

#[allow(unused_imports)]
pub use ask::{AnswerError, ChatReceipt, MessageIntent, QuestionClosed, USER_NAME, UserAnswer};
#[allow(unused_imports)]
pub use blocks::{BLOCKS_FILE, Block, BlockKey, Prober, RuntimeBlocks, WAKE_BUFFER_MS, model_family};
pub use slots::{RuntimeLimits, RuntimeSlots};

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::model::{Graph, Project};

/// Graph MCP tool names exposed to agents.
const OUR_TOOLS: [&str; 11] = [
    "list_peers",
    "send_message",
    "notify",
    "reply_message",
    "cancel_request",
    "post_group",
    "add_member",
    "spawn_node",
    "archive_node",
    "ask",
    "drawing_guide",
];

#[derive(Clone)]
pub struct AgentRuntime {
    state: Arc<Mutex<State>>,
    version: Arc<AtomicU64>,
    /// Wakes [`Self::wait_change`] when the version changes or the runtime stops.
    changed: Arc<(Mutex<()>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    server: Option<Arc<tiny_http::Server>>,
    /// Set when this runtime mirrors a backend: actions are forwarded there.
    remote: Option<Arc<mirror::Binding>>,
    /// The per-CLI limit on running turns, shared with the backend's other graphs.
    slots: Arc<RuntimeSlots>,
    #[cfg(test)]
    threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
}

impl AgentRuntime {
    pub fn start() -> anyhow::Result<Self> {
        Self::start_with(Arc::default())
    }

    /// Starts a runtime whose turns count toward `slots`.
    pub fn start_with(slots: Arc<RuntimeSlots>) -> anyhow::Result<Self> {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| anyhow::anyhow!("{e}"))?);
        let port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(0);
        let rt = Self {
            state: Arc::new(Mutex::new(State {
                graph: Graph::default(),
                graph_rev: 0,
                graph_history: Default::default(),
                nodes: HashMap::new(),
                requests: HashMap::new(),
                next_req: 0,
                total_turns: 0,
                total_usage: Usage::default(),
                group_turns: HashMap::new(),
                max_total_turns: crate::model::Limits::default().max_total_turns,
                paused: false,
                port,
                backend_budget: None,
                backend_budget_warning: false,
                saving: Default::default(),
                create_graph: None,
                blocks: Default::default(),
                gate: Default::default(),
                defaults: Default::default(),
                models: Default::default(),
                trim_keep: Default::default(),
                ready: Default::default(),
            })),
            version: Arc::new(AtomicU64::new(0)),
            changed: Arc::default(),
            shutdown: Arc::new(AtomicBool::new(false)),
            server: Some(server.clone()),
            remote: None,
            slots,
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

    /// Makes this runtime use the backend's usage-limit blocks, as graph `graph`. Call it before
    /// the graph is loaded.
    pub fn share_blocks(&self, blocks: Arc<RuntimeBlocks>, graph: &str) {
        self.lock().blocks = blocks::BlockLink { blocks, graph: graph.to_string() };
    }

    /// Makes this runtime look at the backend's snapshot of the CLIs' defaults.
    pub fn share_defaults(&self, defaults: Arc<defaults::RuntimeDefaults>) {
        self.lock().defaults = defaults;
    }

    /// Makes this runtime note what Claude's models run as in the backend's table.
    pub fn share_models(&self, models: Arc<ModelsSeen>) {
        self.lock().models = models;
    }

    /// Makes the agents' tool calls take part in the backend's stop.
    pub fn share_gate(&self, gate: Arc<change_gate::ChangeGate>) {
        self.lock().gate = gate;
    }

    /// Starts a change an agent asked for; `None` once the backend is stopping.
    pub fn enter_change(&self) -> Option<change_gate::Change> {
        let gate = self.lock().gate.clone();
        gate.enter()
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }

    /// Stops all running agents and terminates this runtime's background scheduler and MCP server.
    pub fn shutdown(&self) {
        if self.remote.is_some() {
            self.detach();
            return;
        }
        self.stop_all();
        self.shutdown.store(true, Ordering::Relaxed);
        self.wake_waiters();
        if let Some(srv) = &self.server {
            srv.unblock();
        }
    }

    /// The names of the agents whose turn runs `runtime`'s CLI now.
    pub fn nodes_running(&self, runtime: crate::model::Runtime) -> Vec<String> {
        let s = self.lock();
        let running = |id| s.nodes.get(&id).is_some_and(|n| n.slot.is_some() && n.turn_runtime == Some(runtime));
        s.graph.nodes.iter().filter(|n| running(n.id)).map(|n| n.name.clone()).collect()
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    pub(crate) fn bump(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
        self.wake_waiters();
    }

    /// Call after the change is stored: taking the lock means a waiter has either seen it or is
    /// already waiting for this signal.
    fn wake_waiters(&self) {
        let (lock, changed) = &*self.changed;
        drop(lock.lock().unwrap_or_else(|e| e.into_inner()));
        changed.notify_all();
    }

    /// Waits until the version differs from `known`, the runtime stops, or `timeout` passes.
    pub fn wait_change(&self, known: u64, timeout: Duration) {
        let (lock, changed) = &*self.changed;
        let deadline = Instant::now() + timeout;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.version() == known && !self.is_shutdown() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            guard = changed.wait_timeout(guard, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Mirrors the editor's graph into the runtime. Session ids stay runtime-owned.
    #[cfg(test)]
    pub fn sync_graph(&self, graph: &Graph) {
        if let Some(b) = &self.remote {
            let mut g = graph.clone();
            let mut rev = self.lock().graph_rev;
            self.push_graph(b, &mut g, &mut rev);
            return;
        }
        let mut s = self.lock();
        sync_graph_locked(&mut s, graph);
    }

    /// Pushes the editor's graph, folding it into what the backend has now: only what the editor
    /// changed since `seen_rev` is applied, so a user edit never wipes what agents did meanwhile.
    /// Runs under a single lock so no runtime mutation can race in between.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn sync_editor(&self, graph: &mut Graph, seen_rev: &mut u64) {
        if let Some(b) = &self.remote {
            self.push_graph(b, graph, seen_rev);
            return;
        }
        // A graph the backend refuses (a name taken) is dropped, as the backend's answer would be.
        if let Ok((merged, rev)) = self.apply_editor_received(Received::Typed(graph), *seen_rev) {
            *graph = merged;
            *seen_rev = rev;
        } else {
            let s = self.lock();
            (*graph, *seen_rev) = (s.graph.clone(), s.graph_rev);
        }
    }

    /// Applies an editor's whole graph (the old way of saving); names are checked for what
    /// changed, legacy duplicate or empty names may survive ordinary edits.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn apply_editor_graph(&self, graph: &mut Graph, seen_rev: u64) -> anyhow::Result<u64> {
        let (merged, rev) = self.apply_editor_received(Received::Typed(graph), seen_rev)?;
        *graph = merged;
        Ok(rev)
    }

    /// Returns a cloned graph if the runtime mutated it (e.g. via `spawn_node` or `archive_node`)
    /// since `seen_rev`.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn take_graph_update(&self, seen_rev: &mut u64) -> Option<Graph> {
        let s = self.lock();
        if s.graph_rev != *seen_rev || self.remote.as_ref().is_some_and(|b| b.editor_is_behind()) {
            *seen_rev = s.graph_rev;
            if let Some(b) = &self.remote {
                b.note_editor_view(&s.graph, s.graph_rev);
            }
            Some(s.graph.clone())
        } else {
            None
        }
    }

    /// Loads a saved project. Open requests are closed as interrupted: use [`Self::resume_project`]
    /// to continue them instead.
    #[allow(dead_code)]
    pub fn load_project(&self, project: &Project) -> u64 {
        self.load_inner(project, false)
    }

    /// Loads a saved project and restores its unfinished work: open requests stay open, queued
    /// items are queued again, and a turn a shutdown cut off will run again (told that it resumed).
    /// With `start` false the restored work waits, paused, until [`Self::continue_paused`] or
    /// [`Self::discard_paused`]: the user decides. Not when it only waits for usage limits whose
    /// reset is still to come ([`waits_only_outside`]): it goes on at that time by itself.
    pub fn resume_project(&self, project: &Project, start: bool) -> u64 {
        let rev = self.load_inner(project, true);
        if !start
            && self.has_unfinished_work()
            && !waits_only_outside(&self.lock(), chrono::Utc::now().timestamp_millis())
        {
            self.lock().paused = true;
            self.bump();
        }
        rev
    }

    /// Whether restored work is waiting for the user's decision.
    #[allow(dead_code)]
    pub fn is_paused(&self) -> bool {
        self.lock().paused
    }

    /// Runs the restored work.
    pub fn continue_paused(&self) {
        if let Some(b) = &self.remote {
            b.post("/continue", serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        if !s.paused {
            return;
        }
        s.paused = false;
        let ids: Vec<u64> = s.nodes.keys().copied().collect();
        for id in ids {
            if s.nodes[&id].queued() > 0 {
                s.log(id, LogKind::System, "▶ 멈췄던 작업을 이어서 진행해요");
            }
        }
        drop(s);
        self.bump();
    }

    /// Drops the restored work: queues are cleared and open requests closed as interrupted.
    pub fn discard_paused(&self) {
        if let Some(b) = &self.remote {
            b.post("/discard", serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        if !s.paused {
            return;
        }
        s.paused = false;
        let now_ms = chrono::Local::now().timestamp_millis();
        let ids: Vec<u64> = s.nodes.keys().copied().collect();
        for &id in &ids {
            let queued = s.queued_requests(id);
            let n = s.nodes.get_mut(&id).unwrap();
            let had = !n.inbox.is_empty();
            n.inbox.clear();
            n.resumed = false;
            if had {
                n.push_log(LogKind::System, "■ 멈췄던 작업을 버렸어요");
            }
            n.drop_steer_stopped();
            s.log_unstarted_stop(id, queued);
        }
        for r in s.requests.values_mut().filter(|r| r.open && r.ask.is_none()) {
            interrupt_request(r, now_ms);
        }
        for &id in &ids {
            s.close_separate_questions(id, "멈췄던 작업을 버려서 닫혔어요");
        }
        s.close_orphan_questions();
        for id in ids {
            s.refresh_status(id);
        }
        s.total_turns = 0;
        s.group_turns.clear();
        drop(s);
        self.bump();
    }

    fn load_inner(&self, project: &Project, resume: bool) -> u64 {
        self.load_inner_at(project, resume, chrono::Utc::now().timestamp().max(0) as u64)
    }

    fn load_inner_at(&self, project: &Project, resume: bool, now_secs: u64) -> u64 {
        let mut s = self.lock();
        for n in s.nodes.values() {
            if let Some(p) = &n.process {
                p.lock().unwrap().kill().ok();
            }
        }
        s.nodes.clear();
        s.requests.clear();
        s.graph = project.graph.clone();
        // A saved agent named "user" could pass itself off as the user: it gets a new name.
        let renamed: Vec<(u64, String, String)> = {
            let old = s.graph.clone();
            let renamed = s.graph.rename_reserved();
            renamed
                .into_iter()
                .map(|(id, name)| {
                    let was = old.node(id).map(|n| n.name.trim().to_string()).unwrap_or_default();
                    (id, was, name)
                })
                .collect()
        };
        s.graph_rev = project.rev.saturating_add(1).max(now_secs).max(s.graph_rev.saturating_add(1));
        s.graph_history = GraphHistory::new(s.graph_rev);
        let rev = s.graph_rev;
        s.max_total_turns = project.graph.limits.max_total_turns.max(1);
        s.total_turns = if resume { project.total_turns } else { 0 };
        s.total_usage = project.total_usage;
        s.group_turns = if resume { project.group_turns.clone() } else { HashMap::new() };

        let now_ms = chrono::Local::now().timestamp_millis();
        let mut max_req_id = 0u64;
        let mut legacy_started = std::collections::HashSet::new();
        if resume {
            let mut mark = |item: &InboxItem| {
                let request = match item {
                    InboxItem::Request(id) => Some(*id),
                    reply => reply
                        .reply_child()
                        .and_then(|child| project.requests.iter().find(|req| req.id == child))
                        .and_then(|req| req.parent),
                };
                if let Some(id) = request {
                    legacy_started.insert(id);
                }
            };
            for queue in project.queues.values() {
                if let Some(item) = queue.running.as_ref() {
                    mark(item);
                }
                // A block's hold started nothing.
                if queue.quota_retry_at_ms.is_some()
                    && !queue.held_by_block
                    && let Some(item) = queue.running.as_ref().or_else(|| queue.inbox.first())
                {
                    mark(item);
                }
            }
        }
        for mut req in project.requests.clone() {
            req.started_ms_missing = false;
            max_req_id = max_req_id.max(req.id);
            s.requests.insert(req.id, req);
        }
        // What an open request waits for is counted anew: an older version may have saved a
        // count that is off (reply-rules spec 2.1).
        let open: Vec<ReqId> = s.requests.values().filter(|r| r.open).map(|r| r.id).collect();
        for id in open {
            let children = s.open_children(id).len();
            s.requests.get_mut(&id).unwrap().pending = children;
        }
        for req in s.requests.values_mut().filter(|r| r.open) {
            if resume && req.started_ms.is_none() && (legacy_started.contains(&req.id) || req.pending > 0) {
                req.started_ms = Some(req.created_ms);
            }
            if !resume {
                interrupt_request(req, now_ms);
            }
        }
        s.next_req = max_req_id.max(project.next_req);

        for n in &project.graph.nodes {
            let mut st = NodeState::new(new_token());
            st.session_id = n.session_id.clone();
            // Legacy log costs carry no session id, so an unmeasured session starts with an unknown baseline.
            st.claude_cost = project.claude_cost.get(&n.id).cloned().or_else(|| {
                n.session_id
                    .as_ref()
                    .filter(|_| n.runtime == crate::model::Runtime::ClaudeCli)
                    .map(|session_id| ClaudeCostBaseline { session_id: session_id.clone(), total_cost_usd: None })
            });
            st.first_turn_done = n.session_id.is_some();
            st.status = if n.archived { Status::Archived } else { Status::Idle };
            st.log = project.logs.get(&n.id).cloned().unwrap_or_default();
            // Turn ids stay unique in a log that outlives the process.
            st.turn_seq = st.log.iter().filter_map(|e| e.turn_id).max().unwrap_or(0);
            st.usage = project.usage.get(&n.id).copied().unwrap_or_default();
            number_legacy_log(&mut st.log);
            drop_superseded(&mut st.log);
            st.next_seq = project.next_seq.get(&n.id).copied().unwrap_or(0).max(st.log_next_seq());
            st.dropped_entries = project.dropped_entries.get(&n.id).copied().unwrap_or(0);
            if let Some(file) = project.log_files.get(&n.id) {
                st.lost_entries = st.dropped_entries;
                st.dropped_entries += file.older;
                st.log_saved = Some(file.next_seq);
            }
            st.notices = project.notices.get(&n.id).cloned().unwrap_or_default();
            st.peers_seen = project.peers_seen.get(&n.id).cloned();
            st.setup_seen = project.setup_seen.get(&n.id).copied();
            st.drawing = project.drawing_told.get(&n.id).cloned().unwrap_or_default();
            st.standin = project.standin.get(&n.id).cloned();
            st.usage_by_runtime = project.usage_by_runtime.get(&n.id).cloned().unwrap_or_default();
            st.standin_return = project.standin_return.get(&n.id).cloned();
            st.standin_declined = project.standin_declined.get(&n.id).copied();
            if resume {
                if let Some(q) = project.queues.get(&n.id) {
                    st.resumed = q.resumed || (q.quota_retry_at_ms.is_some() && !q.held_by_block);
                    if let Some(item) = q.running.clone() {
                        st.inbox.push_back(item);
                        st.resumed = true;
                    }
                    st.inbox.extend(q.inbox.iter().cloned());
                    if let Some(retry_at_ms) = q.quota_retry_at_ms {
                        st.quota_retry_at_ms = Some(retry_at_ms);
                        // A retry, not an error: counted as retrying like before the restart.
                        st.retry =
                            Some(RetryState { kind: health::FailureKind::Quota, attempt: 1, at_ms: retry_at_ms });
                        st.failure_kind = Some(health::FailureKind::Quota);
                        st.status = Status::Error;
                        st.quota_known = q.quota_known;
                        st.quota_since_ms = q.quota_since_ms;
                        st.held_by_block = q.held_by_block;
                        // A failed wait with a known reset that a block covers wakes when the
                        // block goes (see `block_gate`), not only at its own time.
                        st.on_block = !q.held_by_block
                            && q.quota_known
                            && s.blocks
                                .blocks
                                .covering(
                                    n.runtime,
                                    model_family(&project.graph, n, s.defaults.for_node(&project.graph, n).as_ref()),
                                )
                                .is_some();
                    }
                }
            } else if st.log.last().is_some_and(|l| l.kind != LogKind::System || !l.text.starts_with("──")) {
                st.push_log(
                    LogKind::System,
                    "── 프로젝트를 다시 열었어요. 진행 중이던 요청은 중단(interrupted)됐어요. ──",
                );
            }
            s.nodes.insert(n.id, st);
        }
        for (id, was, name) in renamed {
            if let Some(n) = s.nodes.get_mut(&id) {
                n.push_log(LogKind::System, format!("이름 '{was}'는 사용자 전용이라 '{name}'(으)로 바꿨어요"));
            }
        }
        if resume {
            // A question an older backend kept without its `ask` can't go on: its agent hears so
            // (ask-user spec 6).
            let mut legacy: Vec<ReqId> = s
                .requests
                .values()
                .filter(|r| r.open && r.to == 0 && r.ask.is_none() && matches!(r.from, Party::Node(_)))
                .map(|r| r.id)
                .collect();
            legacy.sort_unstable();
            for r in legacy {
                s.deliver_reply(r, LEGACY_QUESTION.into(), true);
            }
            steer::restore(&mut s, project);
            requeue_orphans(&mut s);
            let ids: Vec<u64> = s.nodes.keys().copied().collect();
            for &id in &ids {
                s.refresh_status(id);
            }
            // Work that only waits for a usage limit to reset was not cut off: nothing to tell.
            let outside = waits_only_outside(&s, now_ms);
            for id in ids {
                let has_work = s.nodes.get(&id).is_some_and(|n| !n.inbox.is_empty())
                    || s.requests.values().any(|r| r.open && r.to == id);
                if has_work && !outside {
                    s.log(id, LogKind::System, "── 다시 시작했어요. 멈췄던 작업이 남아 있어요. ──");
                }
            }
        }
        drop(s);
        self.bump();
        rev
    }

    /// Whether any request is still open or any node has queued or running work.
    pub fn has_unfinished_work(&self) -> bool {
        let s = self.lock();
        s.requests.values().any(|r| r.open)
            || s.nodes.values().any(|n| !n.inbox.is_empty() || n.status == Status::Running)
    }

    /// Stops every running process for a backend shutdown without closing any request, so
    /// [`Self::resume_project`] on the saved snapshot continues the work. Take the snapshot first.
    pub fn suspend(&self) {
        let mut s = self.lock();
        for n in s.nodes.values_mut() {
            if let Some(process) = n.process.clone() {
                scheduler::kill_turn(n, &process, KillReason::Suspended);
            } else if n.status == Status::Running {
                scheduler::mark_killed_at(n, KillReason::Suspended, std::time::Instant::now());
            }
        }
        drop(s);
        self.shutdown.store(true, Ordering::Relaxed);
        self.wake_waiters();
        if let Some(srv) = &self.server {
            srv.unblock();
        }
    }

    /// A chat message from the user to any node (edges don't apply to the user).
    pub fn user_message(&self, node: u64, text: String) -> anyhow::Result<MessageReceipt> {
        if let Some(b) = &self.remote {
            // Always a new request, even where questions are open (ask-user spec 4.6).
            let body = serde_json::json!({ "content": text, "new_request": true });
            let v = b.post_result(&format!("/node/{node}/message"), body)?;
            return Ok(serde_json::from_value(v)?);
        }
        let mut s = self.lock();
        let receipt = user_message_locked(&mut s, node, text)?;
        drop(s);
        self.bump();
        Ok(receipt)
    }

    /// Retries a failed or interrupted request as a new user request.
    pub fn retry_request(&self, request_id: ReqId) -> anyhow::Result<MessageReceipt> {
        if let Some(b) = &self.remote {
            let v = b.post_result(&format!("/request/{request_id}/retry"), serde_json::json!({}))?;
            return Ok(serde_json::from_value(v)?);
        }
        let (to, content) = {
            let s = self.lock();
            let req = s.requests.get(&request_id).ok_or_else(|| anyhow::anyhow!("요청이 없어요 (#{request_id})"))?;
            anyhow::ensure!(
                req.ask.is_none() && !req.went_to_user(&s.graph),
                "질문은 다시 보낼 수 없어요. 물었던 요청을 다시 보내 주세요"
            );
            anyhow::ensure!(
                !req.open && matches!(req.status, RequestStatus::Error | RequestStatus::Interrupted),
                "실패하거나 중단된 요청만 다시 보낼 수 있어요"
            );
            (req.to, s.retry_text(req))
        };
        self.user_message(to, content)
    }

    /// Cancels an unstarted user request without disturbing reply ordering.
    pub fn cancel_queued(&self, request_id: ReqId) -> anyhow::Result<()> {
        if let Some(b) = &self.remote {
            b.post_result(&format!("/request/{request_id}/cancel"), serde_json::json!({}))?;
            return Ok(());
        }
        let mut s = self.lock();
        let (to, pos) = waiting_user_request(&s, request_id, "취소할")?;
        s.record_user_request(request_id, None, true);
        if let Some(st) = s.nodes.get_mut(&to) {
            st.inbox.remove(pos);
        }
        let req = s.requests.get_mut(&request_id).expect("just checked");
        let parent = req.parent;
        req.open = false;
        req.pending = 0;
        req.status = RequestStatus::Cancelled;
        req.reply = Some("사용자가 대기 요청을 취소했어요".into());
        req.finished_ms = Some(chrono::Local::now().timestamp_millis());
        if let Some(parent) = parent.and_then(|id| s.requests.get_mut(&id)) {
            parent.pending = parent.pending.saturating_sub(1);
        }
        s.log(to, LogKind::System, format!("요청 #{request_id} · 대기 취소"));
        s.close_orphan_questions();
        s.refresh_status(to);
        drop(s);
        self.bump();
        Ok(())
    }

    /// Changes the text of an unstarted user request. It keeps its id and its place in the queue.
    /// The log shows the new text in place of the old one, which no agent ever received.
    pub fn edit_queued(&self, request_id: ReqId, content: String) -> anyhow::Result<()> {
        if let Some(b) = &self.remote {
            b.post_result(&format!("/request/{request_id}/edit"), serde_json::json!({ "content": content }))?;
            return Ok(());
        }
        anyhow::ensure!(!content.trim().is_empty(), "메시지를 입력해 주세요");
        let mut s = self.lock();
        let (to, _) = waiting_user_request(&s, request_id, "고칠")?;
        let req = s.requests.get_mut(&request_id).expect("just checked");
        if req.content == content {
            return Ok(());
        }
        let old = std::mem::replace(&mut req.content, content.clone());
        // The log has the words it came with, not these.
        req.words_logged = false;
        // Its title came from the old words.
        req.kept = Default::default();
        let sent_ms = req.created_ms;
        let sent_time = req.created_at.clone();
        if let Some(n) = s.nodes.get_mut(&to) {
            n.drop_sent_message(request_id, &old, sent_ms);
        }
        s.log_with(to, LogKind::UserIn, content, LogMeta { req_id: Some(request_id), ..LogMeta::default() });
        if let Some(node) = s.nodes.get_mut(&to) {
            let entry = node.log.last_mut().unwrap();
            entry.time = sent_time;
            entry.ms = sent_ms.max(0) as u64;
        }
        drop(s);
        self.bump();
        Ok(())
    }

    /// Stops `node` and cascades to all dynamically spawned descendants (SPEC §5).
    pub fn stop_node(&self, node: u64) {
        if let Some(b) = &self.remote {
            b.post(&format!("/node/{node}/stop"), serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        stop_node_locked(&mut s, node);
        drop(s);
        self.bump();
    }

    /// Wakes a quota-waiting (or quota-errored) node immediately instead of waiting for `quota_retry_at_ms`.
    pub fn retry_quota_now(&self, node: u64) {
        if let Some(b) = &self.remote {
            b.post(&format!("/node/{node}/retry_now"), serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        let mut need_retry_req = None;
        if let Some(n) = s.nodes.get_mut(&node) {
            n.end_wait();
            n.net_retries = 0;
            // A block stays: this node tests it now instead of waiting for its time.
            n.probe_now = true;
            if n.status == Status::Error {
                n.status = Status::Idle;
            }
            n.push_log(LogKind::System, "↻ 한도 대기를 건너뛰고 지금 다시 시도해요");
            if n.inbox.is_empty() {
                need_retry_req = s
                    .requests
                    .values()
                    .filter(|r| r.to == node && !r.open && r.status == RequestStatus::Error)
                    .max_by_key(|r| r.id)
                    .map(|r| r.id);
            }
        }
        s.refresh_status(node);
        drop(s);
        if let Some(rid) = need_retry_req {
            let _ = self.retry_request(rid);
        }
        self.bump();
    }

    /// Kill all processes, drop all queued messages, close every open request.
    pub fn stop_all(&self) {
        if let Some(b) = &self.remote {
            b.post("/stop_all", serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        let now_ms = chrono::Local::now().timestamp_millis();
        let queued: Vec<_> = s.nodes.keys().map(|&id| (id, s.queued_requests(id))).collect();
        for n in s.nodes.values_mut() {
            n.inbox.clear();
            n.resumed = false;
            n.quota_retry_at_ms = None;
            n.quota_retries = 0;
            n.clear_block_wait();
            // A stop during a retry wait cancels the retry.
            let retrying = n.retry.take().is_some();
            n.net_retries = 0;
            if (retrying || n.failure_kind == Some(health::FailureKind::Quota)) && n.status == Status::Error {
                n.failure_kind = None;
                n.status = Status::Idle;
            }
            if n.status == Status::Running || n.process.is_some() {
                stop_turn(n);
            }
            n.push_log(LogKind::System, "■ 전체 정지");
            n.drop_steer_stopped();
        }
        for (id, requests) in queued {
            s.log_unstarted_stop(id, requests);
        }
        for r in s.requests.values_mut() {
            if r.open && r.ask.is_none() {
                interrupt_request(r, now_ms);
            }
        }
        // Every question closes with what it was asked for, or as a separate one.
        let ids: Vec<u64> = s.nodes.keys().copied().collect();
        for &id in &ids {
            s.close_separate_questions(id, "전체 정지로 닫혔어요");
        }
        s.close_orphan_questions();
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
        if let Some(b) = &self.remote {
            b.post(&format!("/node/{node}/reset"), serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        if let Some(n) = s.nodes.get_mut(&node) {
            n.session_epoch = n.session_epoch.wrapping_add(1);
            n.session_id = None;
            n.claude_cost = None;
            n.first_turn_done = false;
            if let Some(st) = n.standin.as_mut() {
                st.session_id = None;
                st.claude_cost = None;
                st.handed_over = false;
            }
            n.push_log(LogKind::System, "세션을 초기화했어요. 다음 턴은 새 대화로 시작해요.");
        }
        drop(s);
        self.bump();
    }

    pub fn reset_all_sessions(&self) {
        if let Some(b) = &self.remote {
            b.post("/reset_all_sessions", serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        for n in s.nodes.values_mut() {
            n.session_epoch = n.session_epoch.wrapping_add(1);
            n.session_id = None;
            n.claude_cost = None;
            n.first_turn_done = false;
            if let Some(st) = n.standin.as_mut() {
                st.session_id = None;
                st.claude_cost = None;
                st.handed_over = false;
            }
            n.push_log(LogKind::System, "모든 세션을 초기화했어요.");
        }
        drop(s);
        self.bump();
    }

    /// Starts token/cost accounting over for this graph, without changing turns or live work.
    pub fn reset_usage(&self) {
        const MESSAGE: &str = "↺ 사용량(토큰·비용) 예산을 0으로 초기화했어요";
        if let Some(b) = &self.remote {
            b.post("/reset_usage", serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        s.total_usage = Usage::default();
        s.backend_budget = None;
        s.backend_budget_warning = false;
        let mut logged = false;
        for n in s.nodes.values_mut() {
            n.usage = Usage::default();
            if n.active.is_some() || n.status == Status::Running {
                n.push_log(LogKind::System, MESSAGE);
                logged = true;
            }
        }
        if !logged {
            let first = s
                .graph
                .nodes
                .iter()
                .find(|n| !n.archived && s.nodes.contains_key(&n.id))
                .or_else(|| s.graph.nodes.iter().find(|n| s.nodes.contains_key(&n.id)))
                .map(|n| n.id);
            if let Some(id) = first {
                s.log(id, LogKind::System, MESSAGE);
            }
        }
        drop(s);
        self.bump();
    }

    pub fn clear_log(&self, node: u64) {
        if let Some(b) = &self.remote {
            b.post(&format!("/node/{node}/clear_log"), serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        if let Some(n) = s.nodes.get_mut(&node) {
            n.clear_log();
            if s.trim_keep.keeps(node) {
                s.trim_keep.break_off();
            }
        }
        drop(s);
        self.bump();
    }

    pub fn clear_completed_requests(&self) {
        if let Some(b) = &self.remote {
            b.post("/clear_completed_requests", serde_json::json!({}));
            return;
        }
        let mut s = self.lock();
        // A reply that is still queued finds its way through its request.
        let referenced = s.referenced_requests();
        // A closed question under an open request stays: asked again, it gives its answer (2.2).
        let open: std::collections::HashSet<ReqId> = s.requests.values().filter(|r| r.open).map(|r| r.id).collect();
        s.requests.retain(|id, r| {
            r.open
                || referenced.contains(id)
                || (r.ask.is_some() && r.parent.is_some_and(|p| open.contains(&p)))
                // A message that joined an open request shows only inside it (steer spec 4).
                || r.joined_into.is_some_and(|n| open.contains(&n))
        });
        drop(s);
        self.bump();
    }

    pub fn set_archived(&self, node: u64, archived: bool) {
        if let Some(b) = &self.remote {
            b.post(&format!("/node/{node}/archive"), serde_json::json!({ "archived": archived }));
            return;
        }
        let mut s = self.lock();
        set_archived_locked(&mut s, node, archived, ChangeSource::app());
        drop(s);
        self.bump();
    }
}

/// [`AgentRuntime::user_message`] under the lock.
pub(super) fn user_message_locked(s: &mut State, node: u64, text: String) -> anyhow::Result<MessageReceipt> {
    let cfg = s.graph.node(node).ok_or_else(|| anyhow::anyhow!("대상 에이전트가 없어요 (#{node})"))?;
    anyhow::ensure!(!cfg.archived, "보관한 에이전트예요. 먼저 복원해 주세요");
    anyhow::ensure!(!text.trim().is_empty(), "메시지를 입력해 주세요");
    let st = s.nodes.get(&node).ok_or_else(|| anyhow::anyhow!("대상 에이전트의 실행 상태가 없어요"))?;
    let queued = s.paused || st.status == Status::Running || st.active.is_some() || !st.inbox.is_empty();
    let request_id = new_user_request(s, node, text.clone());
    s.log_with(node, LogKind::UserIn, text, LogMeta { req_id: Some(request_id), ..LogMeta::default() });
    Ok(MessageReceipt { request_id, queued })
}

/// A new request of the user's for `node`, at the end of its queue: the turn budgets start over with
/// a fresh task, and a usage-limit wait is tested at once. The caller writes its log line.
fn new_user_request(s: &mut State, node: u64, text: String) -> ReqId {
    // Reset turn budgets when starting a fresh task while the graph is idle.
    let any_active = s.nodes.values().any(|n| n.status == Status::Running || !n.inbox.is_empty())
        || s.requests.values().any(|r| r.open);
    if !any_active {
        // Say so: otherwise the turn budget looks like it refilled by itself.
        if s.total_turns > 0 {
            let used = s.total_turns;
            s.log(node, LogKind::System, format!("↺ 새 작업이라 턴 예산을 다시 0부터 세요 (지난 작업 {used}턴)"));
        }
        s.total_turns = 0;
        s.group_turns.clear();
        for n in s.nodes.values_mut() {
            n.turns = 0;
            if n.status == Status::Error {
                n.status = Status::Idle;
            }
        }
    } else {
        // Only the user's answers are awaited: a new task, but other agents keep their errors.
        s.restart_counts_for_user(node);
        if let Some(n) = s.nodes.get_mut(&node)
            && n.status == Status::Error
        {
            n.status = Status::Idle;
        }
    }
    let request_id = s.new_request(Party::User, node, text, None);
    if let Some(n) = s.nodes.get_mut(&node)
        && (n.quota_retry_at_ms.is_some() || n.retry.is_some_and(|retry| retry.kind == health::FailureKind::Quota))
    {
        n.end_wait();
        n.net_retries = 0;
        // Waiting for a usage-limit block: the user's message tests at once whether it is over.
        n.probe_now = true;
    }
    request_id
}

fn set_archived_locked(s: &mut State, node: u64, archived: bool, source: ChangeSource) {
    if archived {
        stop_node_locked(s, node);
    }
    s.change_graph(source, |graph| {
        if let Some(cfg) = graph.node_mut(node) {
            cfg.archived = archived;
        }
        Ok::<_, std::convert::Infallible>(())
    })
    .unwrap();
    if let Some(st) = s.nodes.get_mut(&node) {
        if archived {
            st.notices.clear();
        }
        if st.status != Status::Running {
            st.status = if archived { Status::Archived } else { Status::Idle };
        }
        st.push_log(
            LogKind::System,
            if archived { "에이전트를 보관(archived)했어요." } else { "에이전트를 복원했어요." },
        );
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
    // Archived by this graph (an older app's whole graph, an undo, another client's diff): its
    // separate questions close, as with the archive button (ask-user spec 2.2).
    let archived: Vec<u64> = graph
        .nodes
        .iter()
        .filter(|n| n.archived && s.graph.node(n.id).is_some_and(|old| !old.archived))
        .map(|n| n.id)
        .collect();
    s.graph = graph.clone();
    s.max_total_turns = graph.limits.max_total_turns.max(1);
    for id in archived {
        s.close_separate_questions(id, "물은 에이전트를 보관했어요");
    }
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
    let open_to_gone: Vec<ReqId> = s.requests.values().filter(|r| r.open && r.to == id).map(|r| r.id).collect();
    for rid in open_to_gone {
        s.deliver_reply(rid, "[system_error] 대상 에이전트가 삭제됐어요".into(), true);
    }
    s.close_separate_questions(id, "물은 에이전트가 삭제됐어요");
    let now_ms = chrono::Local::now().timestamp_millis();
    let asked: Vec<ReqId> =
        s.requests.values().filter(|r| r.open && r.ask.is_some() && r.from == Party::Node(id)).map(|r| r.id).collect();
    for q in asked {
        s.close_question(q, AskOutcome::Closed { reason: "물은 에이전트가 삭제됐어요".into() });
    }
    for r in s.requests.values_mut() {
        if r.open && r.from == Party::Node(id) {
            interrupt_request(r, now_ms);
        }
    }
    s.close_orphan_questions();
    if let Some(n) = s.nodes.remove(&id) {
        // A deleted probe tests nothing: the next agent may.
        if let Some(key) = n.probe {
            s.blocks.blocks.end_probe(key, &s.blocks.me(id));
        }
        if let Some(p) = n.process {
            p.lock().unwrap().kill().ok();
        }
    }
}

/// The user stopped a running turn: kill its process tree (if it has started) and let the turn
/// end, forced after a grace period if the CLI doesn't exit.
fn stop_turn(n: &mut NodeState) {
    match n.process.clone() {
        Some(process) => scheduler::kill_turn(n, &process, KillReason::Stopped),
        None => scheduler::mark_killed_at(n, KillReason::Stopped, std::time::Instant::now()),
    }
}

/// Where a user request waits that no turn has started on: its node and its place in the queue.
/// `action` is what the caller wants to do with it, for the error.
fn waiting_user_request(s: &State, request_id: ReqId, action: &str) -> anyhow::Result<(u64, usize)> {
    const STARTED: &str = "이미 시작한 요청은 중지 버튼을 사용해 주세요";
    let item = InboxItem::Request(request_id);
    let req = s.requests.get(&request_id).ok_or_else(|| anyhow::anyhow!("요청이 없어요 (#{request_id})"))?;
    anyhow::ensure!(req.open && req.from == Party::User, "대기 중인 사용자 요청만 {action} 수 있어요");
    anyhow::ensure!(req.started_ms.is_none(), STARTED);
    let st = s.nodes.get(&req.to).ok_or_else(|| anyhow::anyhow!("대상 에이전트가 없어요"))?;
    let pos = st.inbox.iter().position(|i| *i == item).ok_or_else(|| anyhow::anyhow!("대기열에 없는 요청이에요"))?;
    anyhow::ensure!(waiting_inbox(st, &s.requests).contains(&item), STARTED);
    Ok((req.to, pos))
}

fn stop_node_locked(s: &mut State, node: u64) {
    let mut targets = vec![node];
    targets.extend(s.graph.spawned_descendants(node));
    let cascade_count = targets.len().saturating_sub(1);
    // Before `detach_own_requests`, which would leave them open with no request (ask-user 2.2).
    for &target in &targets {
        s.close_separate_questions(target, "물은 에이전트를 중지했어요");
    }
    for &target in &targets {
        s.detach_own_requests(target);
    }
    for &target in &targets {
        let mut open_reqs = s.queued_requests(target);
        if let Some(n) = s.nodes.get_mut(&target) {
            n.inbox.clear();
            n.resumed = false;
            n.quota_retry_at_ms = None;
            n.quota_retries = 0;
            n.clear_block_wait();
            // A stop during a retry wait cancels the retry.
            let retrying = n.retry.take().is_some();
            n.net_retries = 0;
            if (retrying || n.failure_kind == Some(health::FailureKind::Quota)) && n.status == Status::Error {
                n.failure_kind = None;
                n.status = Status::Idle;
            }
            if n.status == Status::Running || n.process.is_some() {
                stop_turn(n);
            } else {
                n.push_log(LogKind::System, "■ 중지됨");
            }
            n.drop_steer_stopped();
        }
        // Fail all open requests immediately so callers wake up and stopped parents stay closed.
        let mut rest: Vec<_> = s
            .requests
            .values()
            .filter(|r| r.open && r.to == target && !open_reqs.contains(&r.id))
            .map(|r| r.id)
            .collect();
        rest.sort_unstable();
        open_reqs.extend(rest);
        for rid in open_reqs {
            s.record_user_request(rid, None, true);
            s.deliver_reply(rid, "[system_error] 사용자가 중지했어요".into(), true);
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

/// What closes a question saved by an older backend, which dropped its `ask` (ask-user spec 6).
const LEGACY_QUESTION: &str = "[system_error] 예전 버전에서 저장돼 질문을 이어 갈 수 없어요. 필요하면 다시 물어보세요";

/// A node's MCP token: who is calling. Random, as hard to guess as the API token.
fn new_token() -> String {
    crate::remote::random_token()
}

fn short(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() > max { s.chars().take(max).collect::<String>() + "…" } else { s.to_string() }
}

/// Keeps a bounded UTF-8 payload without cutting a character in half.
fn retained(s: &str, bytes: usize) -> String {
    if s.len() <= bytes {
        return s.to_string();
    }
    let mut end = bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// After a resume: an open request nobody is working on (not queued, not running, not waiting
/// on children) would hang forever, e.g. from a save made before queues were saved. Queue it.
fn requeue_orphans(s: &mut State) {
    let queued: std::collections::HashSet<ReqId> = s
        .nodes
        .values()
        .flat_map(|n| n.inbox.iter())
        .filter_map(|i| match i {
            InboxItem::Request(r) => Some(*r),
            reply => reply.reply_child().and_then(|c| s.requests.get(&c)).and_then(|c| c.parent),
        })
        .collect();
    let mut orphans: Vec<(ReqId, u64)> = s
        .requests
        .values()
        .filter(|r| r.open && r.pending == 0 && !queued.contains(&r.id) && !r.is_user_question())
        .map(|r| (r.id, r.to))
        .collect();
    orphans.sort_unstable();
    for (rid, to) in orphans {
        if let Some(n) = s.nodes.get_mut(&to) {
            if let Some(req) = s.requests.get_mut(&rid) {
                req.started_ms.get_or_insert(req.created_ms);
            }
            n.inbox.push_back(InboxItem::Request(rid));
            n.resumed = true;
        }
    }
}
